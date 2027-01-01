//! A deterministic negative control for the dedicated two-window probe.
//! The normal application and devtools builds do not contain this module.
use super::{Result, oneshot};
use crate::ui::semantic_control::{
    ControlError, ControlSource, SemanticControlDescriptor, SemanticControlSet,
};
use gpui::{App, AppContext, AsyncApp, Role};
use std::panic::{AssertUnwindSafe, catch_unwind};

const SEED: u64 = 2530;
const BUTTON: &str = "workspace-restore";
const NAME: &str = "Restore this window";

fn require_detection(check: impl FnOnce()) -> Result<()> {
    catch_unwind(AssertUnwindSafe(check))
        .err()
        .map(|_| ())
        .ok_or("seed 2530 retained entity escaped GPUI leak detection")
}

fn retained_entity(cx: &mut App) -> Result<()> {
    // Observe only this synchronous allocation. A different window may
    // legitimately create entities on the very next turn of the event loop.
    let before = cx.leak_detector_snapshot();
    cx.assert_no_new_leaks(&before);
    // GPUI 0.3 App::new keeps a second strong handle in EntityCreated
    // until the enclosing update is flushed. Reserve and insert the probe
    // directly so the retained clone is the only owner under test.
    let slot = cx.reserve_entity();
    let handle = cx.insert_entity(slot, |_| SEED);
    let weak = handle.downgrade();
    let retained = handle.clone();
    drop(handle);
    require_detection(|| cx.assert_no_new_leaks(&before))?;
    drop(retained);
    if weak.upgrade().is_some() {
        return Err("seed 2530 dropped entity still reachable");
    }
    cx.assert_no_new_leaks(&before);
    Ok(())
}

fn mount(
    window: u64,
    generation: u64,
    name: &str,
) -> std::result::Result<SemanticControlSet, ControlError> {
    let button = SemanticControlDescriptor::new(BUTTON, name, ControlSource::Declarative, None);
    SemanticControlSet::mount(window, generation, vec![button])
}

fn named_panel(window: u64) -> Result<SemanticControlSet> {
    if mount(window, SEED, "").err() != Some(ControlError::MissingLabel) {
        return Err("seed 2530 unnamed button escaped validation");
    }
    let panel = mount(window, SEED, NAME).map_err(|_| "seed 2530 repaired button rejected")?;
    let button = panel
        .dispatch(window, SEED, BUTTON, &[])
        .map_err(|_| "seed 2530 first click rejected")?;
    if button.role() != Role::Button || button.label != NAME {
        return Err("seed 2530 repaired button lost its accessible name or role");
    }
    Ok(panel)
}

fn after_remount(panel: &SemanticControlSet, window: u64) -> Result<()> {
    if panel.dispatch(window, SEED, BUTTON, &[]).err() != Some(ControlError::StaleWindow) {
        return Err("seed 2530 old click reached replacement panel");
    }
    panel
        .dispatch(window, SEED + 1, BUTTON, &[])
        .map(|_| ())
        .map_err(|_| "seed 2530 replacement panel rejected its own click")
}

pub(super) async fn replay(window: u64, cx: &AsyncApp) -> Result<()> {
    let (sent, arrived) = oneshot::channel();
    cx.update(move |cx| {
        retained_entity(cx)?;
        println!("iris-probe: seed {SEED} retained entity detected and released");
        let original = named_panel(window)?;
        println!("iris-probe: seed {SEED} unnamed button rejected and restored");
        let panel = cx.new(|_| original);
        let pending = panel.clone();
        // Queue the click while the original mount is still live. Only the
        // replacement exists by the time GPUI delivers it.
        cx.defer(move |cx| {
            let _ = sent.send(after_remount(pending.read(cx), window));
        });
        panel.update(cx, |controls, _| -> Result<()> {
            controls.close_window();
            *controls = mount(window, SEED + 1, NAME).map_err(|_| "seed 2530 remount failed")?;
            Ok(())
        })
    })?;
    arrived
        .await
        .map_err(|_| "seed 2530 click never delivered")??;
    println!("iris-probe: seed {SEED} late click rejected and fresh click accepted");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_op_detector_cannot_report_a_leak() {
        assert!(require_detection(|| ()).is_err());
    }

    #[test]
    fn only_a_named_replacement_that_rejects_the_old_click_passes() {
        let mut original = named_panel(1).unwrap();
        assert!(after_remount(&original, 1).is_err());
        original.close_window();
        assert!(after_remount(&original, 1).is_err());
        let replacement = mount(1, SEED + 1, NAME).unwrap();
        assert!(after_remount(&replacement, 2).is_err());
        after_remount(&replacement, 1).unwrap();
    }
}
