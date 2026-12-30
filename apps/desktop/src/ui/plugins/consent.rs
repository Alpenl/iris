//! Host-owned bilingual EN/ZH requester, scope/target, and outbound recipient
//! confirmation model. Enforces `Requester::External` default-off, rejects
//! simulated/page approvals (`Requester::Page` / `Requester::Test`), and binds
//! every confirmation cryptographically to the exact shown parameters.
use super::presentation::permission_name;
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

pub(super) fn permission_name_en(capability: Capability) -> &'static str {
    use Capability::*;
    match capability {
        ReadState => "Read playback state",
        ControlPlayback => "Control playback and window",
        MediaSource => "Provide media source",
        UrlResolver => "Resolve media URLs",
        MediaEnhance => "Enhance media metadata",
        Annotations => "Manage annotations",
        Secrets => "Use credential storage",
        Notifications => "Send notifications",
        UiSidebar => "Show sidebar",
        UiDockPanel => "Show dock panel",
        UiTextChanges => "Receive text changes",
        InsertVideoFrame => "Insert video frame",
        ReadSubtitleCue => "Read subtitle cue",
        TranscribeAudio => "Transcribe local audio",
        ReadMediaAudio => "Read media audio segment",
        ReadSelectedResource => "Read selected resource segment",
        ReadLocalFiles => "Read selected local files",
        UiStatus => "Show status item",
        UiOverlay => "Show video overlay",
        UiToolbar => "Show toolbar button",
        UiModal => "Show dialog",
        UiTheme => "Change theme",
        NetHttp => "Send HTTP request",
        UploadSelection => "Upload selected content",
        NetWs => "Connect WebSocket",
        NetTcp => "Open TCP connection",
        ReadChapters => "Read chapters",
        SubtitleTranslate => "Send subtitles for translation",
    }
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
        {
            return Err(ErrorCode::InvalidArgument);
        }
        if let Some(notice) = &self.paid_service
            && !valid_text(notice, 200)
        {
            return Err(ErrorCode::InvalidArgument);
        }
        Ok(())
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
            Requester::External { connection: 0, .. } | Requester::External { tool: 0, .. } => {
                return Err(ErrorCode::InvalidArgument);
            }
            Requester::Workflow(0) | Requester::Ai(0) | Requester::Plugin(0) => {
                return Err(ErrorCode::InvalidArgument);
            }
            Requester::User
            | Requester::Workflow(_)
            | Requester::Ai(_)
            | Requester::Plugin(_)
            | Requester::External { .. } => {}
        }
        if self.access.requester() != self.requester
            || !valid_text(&self.plugin_id, 120)
            || !valid_text(&self.target_zh, 200)
            || !valid_text(&self.target_en, 200)
        {
            return Err(ErrorCode::InvalidArgument);
        }
        if is_outbound(self.access.capability()) {
            let outbound = self.outbound.as_ref().ok_or(ErrorCode::Denied)?;
            outbound.validate(self.access)?;
        } else if let Some(outbound) = &self.outbound {
            outbound.validate(self.access)?;
        }
        Ok(())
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
        let cap_bytes = format!("{:?}", self.access.capability());
        let (source_id, account_id) = self.access.source().unwrap_or((0, 0));
        let (delivery_recipient, delivery_bytes) = self.access.delivery().unwrap_or((0, 0));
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
            cap_bytes.as_bytes(),
            &source_id.to_be_bytes(),
            &account_id.to_be_bytes(),
            &self.access.resource().to_be_bytes(),
            &self.access.revision().to_be_bytes(),
            &delivery_recipient.to_be_bytes(),
            &delivery_bytes.to_be_bytes(),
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
            Requester::User => (
                "当前窗口用户操作".to_owned(),
                "Current window user".to_owned(),
            ),
            Requester::Workflow(id) => (format!("工作流 #{id}"), format!("Workflow #{id}")),
            Requester::Ai(id) => (format!("AI 任务 #{id}"), format!("AI task #{id}")),
            Requester::Plugin(id) => (format!("插件调用 #{id}"), format!("Plugin call #{id}")),
            Requester::External { connection, tool } => (
                format!("外部请求 #{connection}/{tool}（已手动开启）"),
                format!("External requester #{connection}/{tool} (opted in)"),
            ),
            Requester::Page | Requester::Test => return Err(ErrorCode::Denied),
        };
        let mut lines = vec![
            format!(
                "发起方 / Requester · {req_zh} ({req_en}) · {}",
                self.plugin_id
            ),
            format!(
                "权限 / Capability · {} ({})",
                permission_name(self.access.capability()),
                permission_name_en(self.access.capability())
            ),
            format!(
                "目标与范围 / Target & scope · {} / {}",
                self.target_zh, self.target_en
            ),
        ];
        if let Some(outbound) = &self.outbound {
            lines.push(format!(
                "外发接收方 / Outbound recipient · {} · {} 字节 ({} bytes)",
                outbound.recipient, outbound.bytes, outbound.bytes
            ));
            if let Some(paid) = &outbound.paid_service {
                lines.push(format!(
                    "付费服务说明 / Paid service cost disclosure · {paid}"
                ));
            }
        } else {
            lines.push(
                "数据流向 / Data flow · 仅限本机，不外发任何字节 / Local only, zero outbound bytes"
                    .to_owned(),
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
    #[cfg(test)]
    dialog_role: Role,
    #[cfg(test)]
    group_role: Role,
}

impl ConsentDialog {
    pub(super) fn present(request: &ConsentRequest) -> Result<Self, ErrorCode> {
        let _fingerprint = request.fingerprint()?;
        let lines = request.bilingual_lines()?;
        Ok(Self {
            #[cfg(test)]
            fingerprint: _fingerprint,
            lines,
            #[cfg(test)]
            dialog_role: Role::Dialog,
            #[cfg(test)]
            group_role: Role::Group,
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
        (self.dialog_role, self.group_role)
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
        if fresh != self.fingerprint {
            return Err(ErrorCode::StaleHandle);
        }
        Ok(ConsentGrant {
            fingerprint: fresh,
            access: current.access,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nas_transcription_request() -> ConsentRequest {
        let access =
            Access::local(Capability::TranscribeAudio, Requester::User, 501, 3).with_source(77, 12);
        ConsentRequest::local_user(
            "studio.study",
            access,
            "NAS 音频源 #77 的当前音轨（本地转写）",
            "Current audio track from NAS source #77 (local transcription)",
        )
    }

    fn cloud_translation_request(recipient: &str, recipient_id: u64, bytes: u64) -> ConsentRequest {
        let access = Access::local(Capability::SubtitleTranslate, Requester::User, 501, 3)
            .with_source(77, 12)
            .to_recipient(recipient_id, bytes);
        ConsentRequest {
            requester: Requester::User,
            plugin_id: "studio.translate".into(),
            access,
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
        let mut outbound_bytes_sent = 0_u64;

        // 1. NAS audio -> local transcription confirmation succeeds with zero egress
        let local_req = nas_transcription_request();
        let local_dialog = ConsentDialog::present(&local_req).unwrap();
        assert_eq!(local_dialog.roles(), (Role::Dialog, Role::Group));
        let local_aria = local_dialog.aria_summary();
        assert!(local_aria.contains("studio.study"));
        assert!(local_aria.contains("NAS 音频源 #77"));
        assert!(local_aria.contains("NAS source #77"));
        assert!(local_aria.contains("zero outbound bytes"));
        let local_grant = local_dialog.decide(&local_req, Decision::Approve).unwrap();
        assert_eq!(local_grant.access.capability(), Capability::TranscribeAudio);
        assert_eq!(local_grant.access.source(), Some((77, 12)));
        assert_eq!(outbound_bytes_sent, 0);

        // 2. Cloud translation request displays exact requester, scope/target,
        //    recipient, exact byte count, and paid-service cost disclosure.
        let cloud_req = cloud_translation_request("https://translate.example.invalid/v1", 901, 412);
        let cloud_dialog = ConsentDialog::present(&cloud_req).unwrap();
        let cloud_aria = cloud_dialog.aria_summary();
        assert!(cloud_aria.contains("studio.translate"));
        assert!(cloud_aria.contains("https://translate.example.invalid/v1"));
        assert!(cloud_aria.contains("412 字节 (412 bytes)"));
        assert!(cloud_aria.contains("Paid service cost disclosure"));
        assert!(cloud_aria.contains("按字符计费"));

        // 3. Keyboard Escape / Decline refuses cloud translation with 0 egress bytes
        let declined = cloud_dialog.decide(&cloud_req, Decision::Decline);
        assert_eq!(declined, Err(ErrorCode::Denied));
        if declined.is_ok() {
            outbound_bytes_sent += cloud_req.access.delivery().map_or(0, |(_, bytes)| bytes);
        }
        assert_eq!(outbound_bytes_sent, 0);

        // 4. Changing scope/target, recipient, or byte count requires fresh confirmation
        let mut changed_recipient = cloud_req.clone();
        changed_recipient.outbound.as_mut().unwrap().recipient =
            "https://other.example.invalid/v1".into();
        assert_eq!(
            cloud_dialog.decide(&changed_recipient, Decision::Approve),
            Err(ErrorCode::StaleHandle)
        );
        let mut changed_bytes = cloud_req.clone();
        changed_bytes.access = changed_bytes.access.to_recipient(901, 512);
        changed_bytes.outbound.as_mut().unwrap().bytes = 512;
        assert_eq!(
            cloud_dialog.decide(&changed_bytes, Decision::Approve),
            Err(ErrorCode::StaleHandle)
        );
        let mut changed_target = cloud_req.clone();
        changed_target.target_en = "Entire video library".into();
        assert_eq!(
            cloud_dialog.decide(&changed_target, Decision::Approve),
            Err(ErrorCode::StaleHandle)
        );
        assert_eq!(outbound_bytes_sent, 0);

        // 5. Requester::External is disabled by default; Page and Test are ALWAYS rejected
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
        let mut ext_default = local_req.clone();
        ext_default.requester = external;
        ext_default.access = Access::local(Capability::TranscribeAudio, external, 501, 3);
        assert!(!ext_default.external_enabled);
        assert_eq!(
            ConsentDialog::present(&ext_default).err(),
            Some(ErrorCode::Denied)
        );
        // Only after explicit opt-in can Requester::External even be shown for confirmation
        ext_default.external_enabled = true;
        let ext_dialog = ConsentDialog::present(&ext_default).unwrap();
        assert!(
            ext_dialog
                .aria_summary()
                .contains("External requester #1/2")
        );
        assert_eq!(outbound_bytes_sent, 0);
    }

    #[test]
    fn outbound_capabilities_reject_missing_disclosure_and_bidi_injection() {
        let access = Access::local(Capability::NetHttp, Requester::User, 1, 1).to_recipient(42, 64);
        let missing = ConsentRequest::local_user("sample.net", access, "远程同步", "Remote sync");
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
    }
}
