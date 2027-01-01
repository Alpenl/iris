//! Optional single-window development measurement in the native video trial.
//! Retain one submitted command until a frame callback reaches its deadline.
//! Never block GPUI or substitute a direct seek for the original keyboard input.
use super::{Desktop, Phase, Window};
use meter::{Meter, Step};

mod meter;

pub(super) struct Trial {
    pub(super) meter: Meter,
    viewport: [f32; 3],
    hardware_decode: Option<bool>,
}

fn viewport(window: &Window) -> [f32; 3] {
    let size = window.viewport_size();
    [size.width.into(), size.height.into(), window.scale_factor()]
}

impl Desktop {
    pub(crate) fn begin_seek_trial(
        &mut self,
        request: &str,
        window: &Window,
        pixel: Option<[u8; 3]>,
    ) -> Result<(), &'static str> {
        let state = self.player.state();
        if !state.paused || !matches!(pixel, Some([175..=255, ..=80, ..=80])) {
            return Err("expected a paused red frame before timing the seek");
        }
        let vp = viewport(window);
        if !vp.iter().all(|v| v.is_finite() && *v > 0.) {
            return Err("invalid seek trial viewport");
        }
        self.seek_trial = Some(Trial {
            viewport: vp,
            hardware_decode: state.hwdec_active,
            meter: Meter::start(request, state.position)?,
        });
        Ok(())
    }

    pub(crate) fn poll_seek_trial(
        &mut self,
        window: &Window,
        pixel: Option<[u8; 3]>,
    ) -> Result<bool, &'static str> {
        let trial = self.seek_trial.as_mut().ok_or("missing seek trial")?;
        let meter = &mut trial.meter;
        let id = meter.command()?.id();
        let media = self.media.as_ref().filter(|media| media.id() == id);
        let media = media.ok_or("lost the measured playback")?;
        let state = self.player.state();
        if !self.player.is_current(id)
            || self.player.phase() != Phase::Paused
            || trial.viewport != viewport(window)
            || trial.hardware_decode != state.hwdec_active
        {
            return Err("seek trial conditions changed");
        }
        let elapsed = meter.elapsed();
        let blue = matches!(pixel, Some([..=80, ..=80, 175..=255]));
        match meter.poll(state.position, blue, elapsed)? {
            Step::Wait => {}
            Step::Forward(command) => media.send(command).map_err(|_| "seek queue refused")?,
            Step::Verified => {
                let decoder = match state.hwdec_active {
                    Some(true) => "hardware",
                    Some(false) => "software",
                    None => "unknown",
                };
                meter.report(state.position, elapsed, trial.viewport, decoder)?;
                self.seek_trial = None;
                return Ok(true);
            }
        }
        Ok(false)
    }
}
