use super::*;
use crate::ui::kit::Change;
use iris_app::{FeedbackPreview, diagnostics::Scope};

#[test]
fn privacy_explains_local_removal_with_the_controls_available_in_each_language() {
    use super::super::{Command, Page};
    let mut a = Appearance::default();
    for english in [false, true] {
        if english {
            a.apply(Change::Language);
        }
        let text = document([Status::Unavailable; 2], a);
        for (action, page) in [
            (Command::ClearErrors, Page::Errors(Some(true))),
            (Command::IncludeErrors, Page::Errors(Some(false))),
            (Command::DetachErrors, Page::Edit),
        ] {
            let (_, label) = action.label(a, page, false, false);
            assert!(text.contains(label), "{label}");
        }
        assert!(text.contains(a.label("不会改变记录开关", "keeps your recording setting")));
    }
}

#[test]
fn clearing_revokes_the_review_and_preserves_running_or_paused_counting() {
    for (mode, scope) in [(Mode::Normal, Scope::Normal), (Mode::Safe, Scope::Safe)] {
        for recording in [true, false] {
            let mut d = Diagnostics::new(scope);
            d.record_error(Fault::Audio);
            d.set_local_recording(recording);
            let mut feedback = FeedbackPreview::new("合成示例").unwrap();
            assert!(feedback.include_errors(&d));
            let (_, selected) = inspect(mode, &d, |s| assert_eq!(s, "player audio 1\n"));
            let receipt = clear_reviewed(mode, &mut d, selected, Appearance::default());
            assert!(receipt.contains("已清空本窗口"));
            assert!(receipt.contains(if recording {
                "仍会记录"
            } else {
                "仍暂停"
            }));
            assert!(receipt.contains("已复制或导出的内容不受影响"));
            assert!(!feedback.live());
            assert_eq!(feedback.author(), "合成示例");
            let (active, fresh) = inspect(mode, &d, |_| panic!());
            assert_eq!(active, Some(recording));
            assert!(fresh.is_none());
            d.record_error(Fault::Decoder);
            assert_eq!(local_status(mode, &d).unwrap().count, u32::from(recording));
            assert_eq!(services(mode, &d), [Status::Unavailable; 2]);
        }
    }
}

#[test]
fn a_late_error_requires_another_review_even_if_the_user_just_paused() {
    let mut a = Appearance::default();
    a.apply(Change::Language);
    let mut d = Diagnostics::new(Scope::Normal);
    d.record_error(Fault::Open);
    let (_, old) = inspect(Mode::Normal, &d, |_| {});
    d.record_error(Fault::Worker);
    change_recording(Mode::Normal, &mut d, false, a);
    let reply = clear_reviewed(Mode::Normal, &mut d, old, a);
    assert!(reply.contains("Nothing was cleared"));
    let (_, latest) = inspect(Mode::Normal, &d, |text| {
        assert_eq!(text, "player open 1\nplayer worker 1\n");
    });
    let reply = clear_reviewed(Mode::Normal, &mut d, latest, a);
    assert!(reply.contains("still paused") && reply.contains("exported files are unchanged"));
    assert!(inspect(Mode::Normal, &d, |_| panic!()).1.is_none());
}

#[test]
fn matching_totals_cannot_authorize_a_different_window_mode_or_reopened_session() {
    let mut d = Diagnostics::new(Scope::Normal);
    let mut other = Diagnostics::new(Scope::Normal);
    d.record_error(Fault::Surface);
    other.record_error(Fault::Surface);
    let a = Appearance::default();
    let (_, retained) = inspect(Mode::Normal, &d, |_| {});
    for mode in [Mode::Private, Mode::Safe] {
        let (_, ticket) = inspect(Mode::Normal, &d, |_| {});
        clear_reviewed(mode, &mut d, ticket, a);
    }
    let (_, foreign) = inspect(Mode::Normal, &other, |_| {});
    clear_reviewed(Mode::Normal, &mut d, foreign, a);
    clear_reviewed(Mode::Normal, &mut d, None, a);
    assert!(d.current_local(retained.as_ref().unwrap()));
    d.close();
    let mut reopened = Diagnostics::new(Scope::Normal);
    reopened.record_error(Fault::Surface);
    clear_reviewed(Mode::Normal, &mut reopened, retained, a);
    assert_eq!(local_status(Mode::Normal, &reopened).unwrap().count, 1);
    assert_eq!(local_status(Mode::Normal, &other).unwrap().count, 1);
}
