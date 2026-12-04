//! Read-only per-plugin diagnostic snapshot, clear, and redacted report export
//! methods on [`super::WindowSession`].
use super::WindowSession;
use crate::{diagnostics::PluginDiagnosticsSnapshot, hub::PluginStatus};

impl WindowSession {
    /// Returns a point-in-time snapshot of redacted logs, last error, and live
    /// `Ledger` resource reservations for `plugin_id`.
    pub fn plugin_diagnostics(&self, plugin_id: &str) -> PluginDiagnosticsSnapshot {
        self.client.plugin_diagnostics(plugin_id)
    }

    /// Clears recorded log entries, dropped-log count, and last error for `plugin_id`.
    pub fn clear_plugin_diagnostics(&self, plugin_id: &str) {
        self.client.clear_plugin_diagnostics(plugin_id);
    }

    /// Formats a redacted plain-text diagnostics report for `plugin_id`.
    pub fn format_plugin_diagnostics(&self, plugin_id: &str) -> String {
        let status = self
            .list()
            .iter()
            .find(|p| p.id == plugin_id)
            .map(|p| match p.status {
                PluginStatus::Dormant => "等待窗口".to_owned(),
                PluginStatus::Loading => "加载中".to_owned(),
                PluginStatus::Ready => "运行中".to_owned(),
                PluginStatus::Disabled => "已禁用".to_owned(),
                PluginStatus::Stopping => "正在停止".to_owned(),
                PluginStatus::Failed(code) => format!("异常 ({code:?})"),
            })
            .unwrap_or_else(|| "未知".to_owned());
        self.plugin_diagnostics(plugin_id).format_report(&status)
    }
}
