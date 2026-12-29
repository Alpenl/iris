//! Share the account page's window check. Reading settings must never create
//! a pending report, infer device consent or enable a recipient.
use super::Appearance;
use crate::{startup::Mode, ui::account::local_status};
use iris_app::diagnostics::{Channel, Diagnostics, Fault, LocalPreview, Status};

#[cfg(any(test, feature = "devtools"))]
mod receiver;
#[cfg(feature = "devtools")]
pub(super) mod rehearsal;
#[cfg(test)]
mod replay;

pub(super) fn inspect(
    mode: Mode,
    diagnostics: &Diagnostics,
    show: impl FnOnce(&str),
) -> (Option<bool>, Option<LocalPreview>) {
    let Some(local) = local_status(mode, diagnostics) else {
        return (None, None);
    };
    (Some(local.recording), diagnostics.preview_local(show))
}

/// Consume only the counts reviewed in this window. The caller remounts
/// the current counts even on rejection, with a fresh set of actions.
pub(super) fn clear_reviewed(
    mode: Mode,
    diagnostics: &mut Diagnostics,
    reviewed: Option<LocalPreview>,
    a: Appearance,
) -> &'static str {
    let Some(local) = local_status(mode, diagnostics) else {
        return a.label(
            "本窗口没有可清空的错误计数。",
            "There are no error counts to clear in this window.",
        );
    };
    if !reviewed.is_some_and(|ticket| diagnostics.current_local(&ticket)) {
        return a.label(
            "错误计数已变化，本次未清空。请重新核对当前计数。",
            "The error counts changed. Nothing was cleared. Review the latest counts.",
        );
    }
    diagnostics.clear_local();
    if local.recording {
        a.label(
            "已清空本窗口的错误计数，仍会记录新错误。已复制或导出的内容不受影响。",
            "Counts cleared. This window still counts new errors. Copies and exported files are unchanged.",
        )
    } else {
        a.label(
            "已清空本窗口的错误计数，记录仍暂停。已复制或导出的内容不受影响。",
            "Counts cleared. Error counting is still paused. Copies and exported files are unchanged.",
        )
    }
}

pub(super) fn change_recording(
    mode: Mode,
    diagnostics: &mut Diagnostics,
    enabled: bool,
    a: Appearance,
) -> &'static str {
    if local_status(mode, diagnostics).is_none_or(|current| current.recording == enabled) {
        return a.label(
            "本窗口的诊断状态已变化，请重新查看。",
            "Diagnostics changed in this window. Review the current state.",
        );
    }
    diagnostics.set_local_recording(enabled);
    if enabled {
        a.label(
            "已恢复本窗口的错误计数。暂停期间的错误不会补记。",
            "Error counting resumed in this window. Errors during the pause are excluded.",
        )
    } else {
        a.label(
            "已暂停本窗口的错误计数。已有计数仍可查看和清空。",
            "Error counting paused in this window. You can still inspect or clear existing counts.",
        )
    }
}

pub(super) fn recording_note(recording: Option<bool>, a: Appearance) -> &'static str {
    match recording {
        Some(true) => a.label(
            "本窗口正在记录错误计数，关闭窗口后清除。",
            "This window counts errors. Closing the window clears them.",
        ),
        Some(false) => a.label(
            "本窗口的错误计数已暂停，关闭窗口后清除。",
            "Error counting is paused. Closing this window clears the counts.",
        ),
        None => a.label(
            "本窗口不记录错误计数，也不会附加会话记录。",
            "This window keeps no error counts and attaches no session history.",
        ),
    }
}

pub(super) fn services(mode: Mode, diagnostics: &Diagnostics) -> [Status; 2] {
    if mode != Mode::Normal || local_status(mode, diagnostics).is_none() {
        return [Status::Unavailable; 2];
    }
    [Channel::Usage, Channel::Errors].map(|channel| diagnostics.status(channel))
}

pub(super) fn document(services: [Status; 2], a: Appearance) -> String {
    let destination = if services == [Status::Unavailable; 2] {
        a.label("当前没有接收方。两项服务均未启用，不发送、不积压，服务端无留存。", "No recipient is configured. Both services are unavailable. Nothing is sent, queued or retained remotely.")
    } else {
        a.label(
            "请在授权前核对接收方和留存期。",
            "Check the recipient and retention period before giving permission.",
        )
    };
    let example = Fault::Open;
    if a.english() {
        return format!(
            "Both automatic reports are off by default. Importing a profile or restoring a backup cannot grant permission on this device.\n\
             {destination}\n\n\
             These examples contain no records from this window.\n\
             Usage statistics include only the version, platform, feature counts and performance ranges.\n\
             For example, version {} on {}, one file opened and one first frame in under a second.\n\
             Automatic error reports include only the category, code and count, such as {} {} 1.\n\n\
             Turning off a report clears its pending data. Turning it on again never resends old data.\n\
             Local error counts and manual feedback are independent of both reports. Private windows keep no counts. Safe mode pauses automatic reporting.\n\n\
             In Local diagnostics, pausing keeps existing counts. Choosing “Clear error counts” keeps your recording setting and leaves copies and exported files unchanged.\n\
             Feedback only includes counts if you choose “Attach error summary”. You can choose “Remove error summary” in the editor without clearing the local counts.",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            example.category(),
            example.code()
        );
    }
    format!(
        "两项自动上报各自默认关闭。导入资料或恢复备份不会代替本设备授权。\n\
         {destination}\n\n\
         以下是字段示例，不含本窗口记录。\n\
         使用统计只含版本、平台、功能计数和性能区间。\n\
         例如版本 {}，平台 {}，打开 1 次，首帧用时低于 1 秒的有 1 次。\n\
         自动错误摘要只含错误类别、代码和次数，例如 {} {} 1。\n\n\
         关闭其中一项会清除该项待发内容，重新开启不会补报。\n\
         本机错误计数和手动反馈独立于两项上报。隐私窗口不记录，安全模式暂停自动上报。\n\n\
         返回“本机诊断”可暂停记录，已有计数会保留。“清空错误计数”不会改变记录开关，也不会删除已复制或导出的内容。\n\
         只有选择“附上以上错误摘要”才会将计数加入反馈。在编辑页选择“移除错误摘要”会保留本机计数。",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        example.category(),
        example.code()
    )
}

#[cfg(test)]
mod clear_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::{FeedbackPreview, diagnostics::Scope};

    #[test]
    fn paused_window_keeps_the_review_until_clear_and_does_not_restore_counts_on_restart() {
        for (mode, scope) in [(Mode::Normal, Scope::Normal), (Mode::Safe, Scope::Safe)] {
            let mut d = Diagnostics::new(scope);
            assert_eq!(services(mode, &d), [Status::Unavailable; 2]);
            let (recording, preview) = inspect(mode, &d, |_| panic!());
            assert_eq!(recording, Some(true));
            assert!(preview.is_none());
            d.record_error(Fault::Decoder);
            let mut report = FeedbackPreview::new("合成示例").unwrap();
            assert!(report.include_errors(&d));
            assert!(
                change_recording(mode, &mut d, false, Appearance::default()).contains("已暂停")
            );
            d.record_error(Fault::Open);
            let (paused, ticket) = inspect(mode, &d, |s| assert_eq!(s, "player decoder 1\n"));
            assert_eq!(paused, Some(false));
            assert!(recording_note(paused, Appearance::default()).contains("已暂停"));
            assert!(
                change_recording(mode, &mut d, false, Appearance::default()).contains("已变化")
            );
            assert!(change_recording(mode, &mut d, true, Appearance::default()).contains("已恢复"));
            assert!(report.current(&d));
            assert_eq!(report.author(), "合成示例");
            assert_eq!(
                report.text(),
                "合成示例\n\n本机错误摘要\nplayer decoder 1\n"
            );
            d.clear_local();
            assert!(!report.live());
            assert!(d.export_local(ticket.unwrap(), |_| panic!()).is_none());
            change_recording(mode, &mut d, false, Appearance::default());
            d.close();
            assert_eq!(inspect(mode, &d, |_| panic!()).0, None);
            let fresh = Diagnostics::new(scope);
            assert_eq!(inspect(mode, &fresh, |_| panic!()).0, Some(true));
            assert_eq!(services(mode, &fresh), [Status::Unavailable; 2]);
        }
    }

    #[test]
    fn settings_and_local_actions_cannot_borrow_private_or_mismatched_state() {
        let mut normal = Diagnostics::new(Scope::Normal);
        normal.record_error(Fault::Audio);
        normal.set_available(Channel::Errors, true);
        normal.set_consent(Channel::Errors, true);
        for mode in [
            Mode::Private,
            Mode::Safe,
            #[cfg(feature = "devtools")]
            Mode::Probe,
        ] {
            let (recording, ticket) = inspect(mode, &normal, |_| panic!());
            assert!(recording.is_none() && ticket.is_none());
            assert!(recording_note(recording, Appearance::default()).contains("不记录"));
            assert!(
                change_recording(mode, &mut normal, false, Appearance::default())
                    .contains("已变化")
            );
            assert_eq!(services(mode, &normal), [Status::Unavailable; 2]);
        }
        assert_eq!(inspect(Mode::Normal, &normal, |_| {}).0, Some(true));
        assert_eq!(
            services(Mode::Normal, &normal),
            [Status::Unavailable, Status::On]
        );
        let mut private = Diagnostics::new(Scope::Private);
        change_recording(Mode::Private, &mut private, true, Appearance::default());
        private.record_error(Fault::Worker);
        assert!(inspect(Mode::Private, &private, |_| panic!()).1.is_none());
    }

    #[test]
    fn english_diagnostics_explain_the_window_and_do_not_offer_a_recipient() {
        let mut a = Appearance::default();
        a.apply(crate::ui::kit::Change::Language);
        let mut d = Diagnostics::new(Scope::Normal);
        d.record_error(Fault::Audio);
        let details = document(services(Mode::Normal, &d), a);
        for part in [
            "off by default",
            "No recipient",
            "Nothing is sent",
            "player open 1",
            "Private windows",
            "Safe mode",
        ] {
            assert!(details.contains(part), "{part}");
        }
        assert!(!details.contains("audio"));
        assert!(change_recording(Mode::Normal, &mut d, false, a).contains("paused"));
        assert!(recording_note(inspect(Mode::Normal, &d, |_| {}).0, a).contains("paused"));
        assert!(change_recording(Mode::Normal, &mut d, true, a).contains("resumed"));
        assert!(
            recording_note(inspect(Mode::Private, &d, |_| panic!()).0, a)
                .contains("no error counts")
        );
    }

    #[test]
    fn examples_do_not_use_live_counts_or_an_unverified_retention_period() {
        let mut d = Diagnostics::new(Scope::Normal);
        d.record_error(Fault::Audio);
        let help = document(services(Mode::Normal, &d), Appearance::default());
        for part in [
            "各自默认关闭",
            "没有接收方",
            "服务端无留存",
            "字段示例",
            "版本",
            "平台",
            "功能计数",
            "性能区间",
            "player open 1",
            "不会补报",
        ] {
            assert!(help.contains(part), "{part}");
        }
        assert!(!help.contains("audio") && !help.contains("天"));
        for channel in [Channel::Usage, Channel::Errors] {
            assert!(d.preview(channel, |_| panic!()).is_none());
        }
    }

    #[test]
    fn inspecting_pausing_and_clearing_do_not_consume_either_simulated_channel() {
        use iris_app::diagnostics::{Metric, Report};
        for usage in [false, true] {
            for errors in [false, true] {
                let mut d = Diagnostics::new(Scope::Normal);
                for (channel, enabled) in [(Channel::Usage, usage), (Channel::Errors, errors)] {
                    d.set_available(channel, true);
                    d.set_consent(channel, enabled);
                }
                d.record_usage(Metric::Open);
                d.record_error(Fault::Surface);
                let states = [usage, errors].map(|on| if on { Status::On } else { Status::Off });
                assert_eq!(services(Mode::Normal, &d), states);
                let before = [Channel::Usage, Channel::Errors].map(|ch| d.preview(ch, |_| {}));
                let (_, ticket) = inspect(Mode::Normal, &d, |s| assert_eq!(s, "video surface 1\n"));
                change_recording(Mode::Normal, &mut d, false, Appearance::default());
                let (_, selected) = inspect(Mode::Normal, &d, |_| {});
                clear_reviewed(Mode::Normal, &mut d, selected, Appearance::default());
                assert!(!ticket.unwrap().live());
                assert_eq!(services(Mode::Normal, &d), states);
                let [statistics, faults] = before;
                assert_eq!(statistics.is_some(), usage);
                assert_eq!(faults.is_some(), errors);
                if let Some(ticket) = statistics {
                    let count = d.publish(ticket, |sample| match sample {
                        Report::Usage { counts, .. } => counts[&Metric::Open],
                        _ => panic!("unexpected automatic error"),
                    });
                    assert_eq!(count, Some(1));
                }
                if let Some(ticket) = faults {
                    let count = d.publish(ticket, |sample| match sample {
                        Report::Errors { counts } => counts[&Fault::Surface],
                        _ => panic!("unexpected usage statistic"),
                    });
                    assert_eq!(count, Some(1));
                }
            }
        }
    }
}
