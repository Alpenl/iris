//! Read-only per-plugin diagnostic snapshot, clear, and redacted report export
//! methods on [`super::WindowSession`].
use super::WindowSession;
use crate::{
    diagnostics::{PluginDiagnosticsSnapshot, error_code_display},
    hub::PluginStatus,
};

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
                PluginStatus::Dormant => "Dormant".to_owned(),
                PluginStatus::Loading => "Loading".to_owned(),
                PluginStatus::Ready => "Running".to_owned(),
                PluginStatus::Disabled => "Disabled".to_owned(),
                PluginStatus::Stopping => "Stopping".to_owned(),
                PluginStatus::FaultSuspended => "FaultSuspended".to_owned(),
                PluginStatus::Failed(code) => format!("Failed ({})", error_code_display(code)),
            })
            .unwrap_or_else(|| "Unknown".to_owned());
        self.plugin_diagnostics(plugin_id).format_report(&status)
    }
}
