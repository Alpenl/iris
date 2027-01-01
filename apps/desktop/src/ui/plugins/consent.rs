//! Host-owned bilingual EN/ZH requester, scope/target, and outbound recipient
//! confirmation model. Enforces `Requester::External` default-off, rejects
//! simulated/page approvals (`Requester::Page` / `Requester::Test`), and binds
//! every confirmation cryptographically to the exact shown parameters.
use super::presentation::{capability_id, permission_label, permission_name};
#[cfg(test)]
use gpui::Role;
use iris_base::{fs_util::new_file::checkpoint_digest, text::has_control_or_bidi};
use iris_plugin_host::{
    Capability,
    grants::{Access, Requester},
    highlights::ErrorCode,
};

fn valid_text(value: &str, max_chars: usize) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && trimmed.len() == value.len()
        && trimmed.chars().count() <= max_chars
        && !has_control_or_bidi(trimmed)
        && !trimmed.contains(['\u{2028}', '\u{2029}'])
}

pub(super) fn is_outbound(capability: Capability) -> bool {
    matches!(
        capability,
        Capability::NetHttp
            | Capability::UploadSelection
            | Capability::NetWs
            | Capability::NetTcp
            | Capability::SubtitleTranslate
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OutboundDisclosure {
    pub recipient: String,
    pub recipient_id: u64,
    pub bytes: u64,
    pub paid_service: Option<String>,
}

impl OutboundDisclosure {
    fn validate(&self, access: Access) -> Result<(), ErrorCode> {
        if !valid_text(&self.recipient, 200)
            || self.recipient_id == 0
            || self.bytes == 0
            || access.delivery() != Some((self.recipient_id, self.bytes))
            || self
                .paid_service
                .as_deref()
                .is_some_and(|n| !valid_text(n, 200))
        {
            Err(ErrorCode::InvalidArgument)
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ConsentRequest {
    pub requester: Requester,
    pub plugin_id: String,
    pub access: Access,
    pub target_zh: String,
    pub target_en: String,
    pub outbound: Option<OutboundDisclosure>,
    pub external_enabled: bool,
}

impl ConsentRequest {
    pub(super) fn local_user(
        plugin_id: impl Into<String>,
        access: Access,
        target_zh: impl Into<String>,
        target_en: impl Into<String>,
    ) -> Self {
        Self {
            requester: Requester::User,
            plugin_id: plugin_id.into(),
            access,
            target_zh: target_zh.into(),
            target_en: target_en.into(),
            outbound: None,
            external_enabled: false,
        }
    }

    pub(super) fn validate(&self) -> Result<(), ErrorCode> {
        match self.requester {
            Requester::Page | Requester::Test => return Err(ErrorCode::Denied),
            Requester::External { .. } if !self.external_enabled => return Err(ErrorCode::Denied),
            Requester::External { connection: 0, .. }
            | Requester::External { tool: 0, .. }
            | Requester::Workflow(0)
            | Requester::Ai(0)
            | Requester::Plugin(0) => return Err(ErrorCode::InvalidArgument),
            _ => {}
        }
        if self.access.requester() != self.requester
            || !valid_text(&self.plugin_id, 120)
            || !valid_text(&self.target_zh, 200)
            || !valid_text(&self.target_en, 200)
        {
            return Err(ErrorCode::InvalidArgument);
        }
        if is_outbound(self.access.capability()) {
            self.outbound
                .as_ref()
                .ok_or(ErrorCode::Denied)?
                .validate(self.access)
        } else if self.outbound.is_some() || self.access.delivery().is_some() {
            Err(ErrorCode::InvalidArgument)
        } else {
            Ok(())
        }
    }

    pub(super) fn fingerprint(&self) -> Result<[u8; 32], ErrorCode> {
        self.validate()?;
        let (req_tag, req_a, req_b) = match self.requester {
            Requester::User => (1_u8, 0_u64, 0_u64),
            Requester::Workflow(id) => (2_u8, id, 0_u64),
            Requester::Ai(id) => (3_u8, id, 0_u64),
            Requester::Plugin(id) => (4_u8, id, 0_u64),
            Requester::External { connection, tool } => (5_u8, connection, tool),
            Requester::Page | Requester::Test => return Err(ErrorCode::Denied),
        };
        let (source_id, account_id) = self.access.source().unwrap_or((0, 0));
        let (deliv_id, deliv_bytes) = self.access.delivery().unwrap_or((0, 0));
        let (recipient, recipient_id, bytes, paid) = match &self.outbound {
            Some(out) => (
                out.recipient.as_bytes(),
                out.recipient_id,
                out.bytes,
                out.paid_service.as_deref().unwrap_or("").as_bytes(),
            ),
            None => (&[][..], 0_u64, 0_u64, &[][..]),
        };
        Ok(checkpoint_digest(&[
            b"iris-consent/v1",
            &[req_tag],
            &req_a.to_be_bytes(),
            &req_b.to_be_bytes(),
            self.plugin_id.as_bytes(),
            capability_id(self.access.capability()).as_bytes(),
            &source_id.to_be_bytes(),
            &account_id.to_be_bytes(),
            &self.access.resource().to_be_bytes(),
            &self.access.revision().to_be_bytes(),
            &deliv_id.to_be_bytes(),
            &deliv_bytes.to_be_bytes(),
            self.target_zh.as_bytes(),
            self.target_en.as_bytes(),
            recipient,
            &recipient_id.to_be_bytes(),
            &bytes.to_be_bytes(),
            paid,
        ]))
    }

    pub(super) fn bilingual_lines(&self) -> Result<Vec<String>, ErrorCode> {
        self.validate()?;
        let (req_zh, req_en) = match self.requester {
            Requester::User => ("当前窗口用户操作".into(), "Current window user".into()),
            Requester::Workflow(id) => (format!("工作流 #{id}"), format!("Workflow #{id}")),
            Requester::Ai(id) => (format!("AI 任务 #{id}"), format!("AI task #{id}")),
            Requester::Plugin(id) => (format!("插件调用 #{id}"), format!("Plugin call #{id}")),
            Requester::External { connection, tool } => (
                format!("外部请求 #{connection}/{tool}（已手动开启）"),
                format!("External requester #{connection}/{tool} (opted in)"),
            ),
            Requester::Page | Requester::Test => return Err(ErrorCode::Denied),
        };
        let cap = self.access.capability();
        let mut lines = vec![
            format!(
                "发起方 / Requester · {req_zh} ({req_en}) · {}",
                self.plugin_id
            ),
            format!(
                "权限 / Capability · {} ({})",
                permission_name(cap),
                permission_label(cap, true)
            ),
            format!(
                "目标与范围 / Target & scope · {} / {}",
                self.target_zh, self.target_en
            ),
        ];
        if let Some(out) = &self.outbound {
            lines.push(format!(
                "外发接收方 / Outbound recipient · {} · {} 字节 ({} bytes)",
                out.recipient, out.bytes, out.bytes
            ));
            if let Some(paid) = &out.paid_service {
                lines.push(format!(
                    "付费服务说明 / Paid service cost disclosure · {paid}"
                ));
            }
        } else {
            lines.push(
                "数据流向 / Data flow · 仅限本机，不外发任何字节 / Local only, zero outbound bytes"
                    .into(),
            );
        }
        Ok(lines)
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Approve,
    Decline,
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ConsentGrant {
    pub fingerprint: [u8; 32],
    pub access: Access,
}

#[derive(Clone, Debug)]
pub(super) struct ConsentDialog {
    #[cfg(test)]
    fingerprint: [u8; 32],
    lines: Vec<String>,
}

impl ConsentDialog {
    pub(super) fn present(request: &ConsentRequest) -> Result<Self, ErrorCode> {
        let _fingerprint = request.fingerprint()?;
        Ok(Self {
            #[cfg(test)]
            fingerprint: _fingerprint,
            lines: request.bilingual_lines()?,
        })
    }

    pub(super) fn lines(&self) -> &[String] {
        &self.lines
    }

    #[cfg(test)]
    pub(super) fn aria_summary(&self) -> String {
        self.lines.join("\n")
    }

    #[cfg(test)]
    pub(super) fn roles(&self) -> (Role, Role) {
        (Role::Dialog, Role::Group)
    }

    #[cfg(test)]
    pub(super) fn decide(
        &self,
        current: &ConsentRequest,
        decision: Decision,
    ) -> Result<ConsentGrant, ErrorCode> {
        if decision != Decision::Approve {
            return Err(ErrorCode::Denied);
        }
        let fresh = current.fingerprint()?;
        (fresh == self.fingerprint)
            .then_some(ConsentGrant {
                fingerprint: fresh,
                access: current.access,
            })
            .ok_or(ErrorCode::StaleHandle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nas_transcription_request() -> ConsentRequest {
        ConsentRequest::local_user(
            "studio.study",
            Access::local(Capability::TranscribeAudio, Requester::User, 501, 3).with_source(77, 12),
            "NAS 音频源 #77 的当前音轨（本地转写）",
            "Current audio track from NAS source #77 (local transcription)",
        )
    }

    fn cloud_translation_request(recipient: &str, recipient_id: u64, bytes: u64) -> ConsentRequest {
        ConsentRequest {
            requester: Requester::User,
            plugin_id: "studio.translate".into(),
            access: Access::local(Capability::SubtitleTranslate, Requester::User, 501, 3)
                .with_source(77, 12)
                .to_recipient(recipient_id, bytes),
            target_zh: "本次转写的字幕文本（仅选定段落）".into(),
            target_en: "Transcribed subtitle text (selected segments only)".into(),
            outbound: Some(OutboundDisclosure {
                recipient: recipient.into(),
                recipient_id,
                bytes,
                paid_service: Some(
                    "第三方翻译 API 按字符计费，确认后才会发送 / Third-party API bills per character"
                        .into(),
                ),
            }),
            external_enabled: false,
        }
    }

    #[test]
    fn m3_1f_nas_local_transcription_refuses_unapproved_cloud_translation_with_zero_egress() {
        let local_req = nas_transcription_request();
        let local_dialog = ConsentDialog::present(&local_req).unwrap();
        assert_eq!(local_dialog.roles(), (Role::Dialog, Role::Group));
        let local_aria = local_dialog.aria_summary();
        for s in [
            "studio.study",
            "NAS 音频源 #77",
            "NAS source #77",
            "zero outbound bytes",
        ] {
            assert!(local_aria.contains(s));
        }
        let local_grant = local_dialog.decide(&local_req, Decision::Approve).unwrap();
        assert_eq!(
            (local_grant.access.capability(), local_grant.access.source()),
            (Capability::TranscribeAudio, Some((77, 12)))
        );

        let cloud_req = cloud_translation_request("https://translate.example.invalid/v1", 901, 412);
        let cloud_dialog = ConsentDialog::present(&cloud_req).unwrap();
        let cloud_aria = cloud_dialog.aria_summary();
        for s in [
            "studio.translate",
            "https://translate.example.invalid/v1",
            "412 字节 (412 bytes)",
            "Paid service cost disclosure",
            "按字符计费",
        ] {
            assert!(cloud_aria.contains(s));
        }
        assert_eq!(
            cloud_dialog.decide(&cloud_req, Decision::Decline),
            Err(ErrorCode::Denied)
        );

        for mutate in [
            (|r: &mut ConsentRequest| {
                r.outbound.as_mut().unwrap().recipient = "https://other.example.invalid/v1".into()
            }) as fn(&mut _),
            |r| {
                r.access = r.access.to_recipient(901, 512);
                r.outbound.as_mut().unwrap().bytes = 512;
            },
            |r| r.target_en = "Entire video library".into(),
        ] {
            let mut mutated = cloud_req.clone();
            mutate(&mut mutated);
            assert_eq!(
                cloud_dialog.decide(&mutated, Decision::Approve),
                Err(ErrorCode::StaleHandle)
            );
        }

        for forbidden in [Requester::Page, Requester::Test] {
            let mut req = local_req.clone();
            req.requester = forbidden;
            req.access = Access::local(Capability::TranscribeAudio, forbidden, 501, 3);
            req.external_enabled = true;
            assert_eq!(ConsentDialog::present(&req).err(), Some(ErrorCode::Denied));
        }
        let external = Requester::External {
            connection: 1,
            tool: 2,
        };
        let mut ext = local_req;
        ext.requester = external;
        ext.access = Access::local(Capability::TranscribeAudio, external, 501, 3);
        assert_eq!(ConsentDialog::present(&ext).err(), Some(ErrorCode::Denied));
        ext.external_enabled = true;
        assert!(
            ConsentDialog::present(&ext)
                .unwrap()
                .aria_summary()
                .contains("External requester #1/2")
        );
    }

    #[test]
    fn outbound_capabilities_reject_missing_disclosure_bidi_and_smuggled_local_delivery() {
        let missing = ConsentRequest::local_user(
            "sample.net",
            Access::local(Capability::NetHttp, Requester::User, 1, 1).to_recipient(42, 64),
            "远程同步",
            "Remote sync",
        );
        assert_eq!(
            ConsentDialog::present(&missing).err(),
            Some(ErrorCode::Denied)
        );

        let mut bidi = cloud_translation_request("https://good.example\u{202E}evil", 901, 64);
        bidi.access = bidi.access.to_recipient(901, 64);
        assert_eq!(
            ConsentDialog::present(&bidi).err(),
            Some(ErrorCode::InvalidArgument)
        );

        let smuggled = ConsentRequest::local_user(
            "studio.study",
            Access::local(Capability::TranscribeAudio, Requester::User, 501, 3)
                .to_recipient(901, 412),
            "本地转写",
            "Local transcription",
        );
        assert_eq!(
            ConsentDialog::present(&smuggled).err(),
            Some(ErrorCode::InvalidArgument)
        );
    }
}
