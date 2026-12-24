//! Simulated service for the two discussion examples. The journal stores
//! operation IDs and targets only. It never records submitted text.
use iris_plugin_sdk::{
    api::{
        content::{ContentAction, ContentOutcome},
        v2::{HostCommand, Id},
    },
    ui::{self, SectionBuilder},
};

#[derive(Default)]
pub struct MockService {
    pub writes: Vec<(Id, String, String)>,
    drop_next: bool,
    unknown: Option<Id>,
}

impl MockService {
    pub fn controls(&self, section: SectionBuilder) -> SectionBuilder {
        if self.unknown.is_some() {
            section.button("结果未知 · 核对写入", "verify", None, true)
        } else {
            section.button(
                if self.drop_next {
                    "取消模拟丢失回执"
                } else {
                    "模拟下次丢失回执"
                },
                "simulate",
                None,
                false,
            )
        }
    }

    pub fn can_write(&self, action: &ContentAction) -> bool {
        self.unknown.is_none()
            && self.writes.len() < 256
            && self.writes.iter().all(|w| w.0 != action.invocation_id)
    }

    pub fn commit(&mut self, action: &ContentAction, target: &str) -> HostCommand {
        self.writes.push((
            action.invocation_id,
            action.action_id.clone(),
            target.to_owned(),
        ));
        if std::mem::take(&mut self.drop_next) {
            self.unknown = Some(action.invocation_id);
            ui::content_result(
                action,
                ContentOutcome::Unknown,
                Some("响应丢失，请先核对写入".into()),
            )
        } else {
            ui::content_result(
                action,
                ContentOutcome::Confirmed,
                Some("已在本窗口模拟写入".into()),
            )
        }
    }

    pub fn pending(&self) -> bool {
        self.unknown.is_some()
    }

    pub fn control(&mut self, id: &str) -> Vec<HostCommand> {
        match id {
            "simulate" if !self.pending() => self.drop_next = !self.drop_next,
            "verify"
                if let Some(invocation_id) = self.unknown
                    && self.writes.iter().any(|w| w.0 == invocation_id) =>
            {
                self.unknown = None;
                return vec![HostCommand::ContentResult {
                    invocation_id,
                    outcome: ContentOutcome::Confirmed,
                    message: Some("核对完成，已保存一次".into()),
                }];
            }
            _ => {}
        }
        vec![]
    }
}
