//! Read-only per-plugin diagnostics snapshot, clear, and redacted report export
//! forwarding on [`super::PluginController`].

use iris_plugin_host::PluginDiagnosticsSnapshot;

use super::PluginController;

impl PluginController {
    /// Returns a point-in-time snapshot of redacted logs, last error, and live
    /// `Ledger` resource reservations for `plugin_id`.
    pub fn plugin_diagnostics(&self, plugin_id: &str) -> PluginDiagnosticsSnapshot {
        self.window.plugin_diagnostics(plugin_id)
    }

    /// Clears recorded log entries, dropped-log count, and last error for `plugin_id`.
    pub fn clear_plugin_diagnostics(&self, plugin_id: &str) {
        self.window.clear_plugin_diagnostics(plugin_id);
    }

    /// Formats a redacted plain-text diagnostics report for `plugin_id`.
    pub fn format_plugin_diagnostics(&self, plugin_id: &str) -> String {
        self.window.format_plugin_diagnostics(plugin_id)
    }
}
