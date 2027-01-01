//! The only retained command belongs to this window and this single key press.
//! Time starts before GPUI input dispatch. No requested duration is added to a reading.
use iris_app::{Action, Command, Receipt};
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    Wait,
    Forward(Command),
    Verified,
}

pub(in crate::ui) struct Meter {
    nonce: String,
    delay: Duration,
    origin: Duration,
    start: Instant,
    queued: Option<(Command, Duration)>,
    forwarded: Option<Duration>,
    applied: Option<Duration>,
    target: Option<Duration>,
    invalid: bool,
}

impl Meter {
    pub(super) fn start(request: &str, origin: Duration) -> Result<Self, &'static str> {
        const BAD: &str = "invalid seek timing request";
        let (nonce, millis) = request.split_once(':').ok_or(BAD)?;
        let ms: u64 = millis.parse().map_err(|_| BAD)?;
        if nonce.len() != 16
            || !nonce
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            || ms > 1000
            || ms.to_string() != millis
            || !(Duration::from_millis(200)..Duration::from_millis(4900)).contains(&origin)
        {
            return Err(BAD);
        }
        Ok(Self {
            nonce: nonce.into(),
            delay: Duration::from_millis(ms),
            origin,
            start: Instant::now(),
            queued: None,
            forwarded: None,
            applied: None,
            target: None,
            invalid: false,
        })
    }

    pub(in crate::ui) fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    /// For the zero-delay control the original media.send must run immediately.
    pub(in crate::ui) fn queue(&mut self, command: Command) -> bool {
        if self.queued.is_some() || command.action() != Action::SeekBy(5) {
            self.invalid = true;
            return true;
        }
        let elapsed = self.elapsed();
        self.queued = Some((command, elapsed));
        if self.delay.is_zero() {
            self.forwarded = Some(elapsed);
        }
        !self.delay.is_zero()
    }

    pub(super) fn command(&self) -> Result<Command, &'static str> {
        self.queued
            .map(|(command, _)| command)
            .ok_or("right key did not submit a seek")
    }

    pub(in crate::ui) fn observe(&mut self, receipt: Receipt, elapsed: Duration) {
        if self.command() != Ok(receipt.command()) {
            return;
        }
        if self.forwarded.is_none()
            || self.applied.is_some()
            || matches!(receipt, Receipt::Rejected(_))
        {
            self.invalid = true;
        } else {
            self.applied = Some(elapsed);
        }
    }

    pub(super) fn poll(
        &mut self,
        position: Duration,
        blue: bool,
        elapsed: Duration,
    ) -> Result<Step, &'static str> {
        if self.invalid {
            return Err("unexpected command or seek receipt");
        }
        let (command, entered) = self.queued.ok_or("missing seek")?;
        if self.forwarded.is_none() {
            if position != self.origin || blue {
                return Err("paused frame changed before the seek");
            }
            if elapsed >= entered.saturating_add(self.delay) {
                self.forwarded = Some(elapsed);
                return Ok(Step::Forward(command));
            }
        } else if position.abs_diff(self.origin.saturating_add(Duration::from_secs(5)))
            <= Duration::from_millis(100)
        {
            // The fixture has one frame per 100 ms. Old red pixels can still
            // accompany a correct clock, and the receipt is independent of both.
            self.target.get_or_insert(elapsed);
            if self.applied.is_some() && blue {
                return Ok(Step::Verified);
            }
        }
        Ok(Step::Wait)
    }

    pub(super) fn report(
        &self,
        position: Duration,
        elapsed: Duration,
        viewport: [f32; 3],
        decoder: &'static str,
    ) -> Result<(), &'static str> {
        let (Some((_, entered)), Some(forwarded), Some(applied), Some(target)) =
            (self.queued, self.forwarded, self.applied, self.target)
        else {
            return Err("incomplete seek timing");
        };
        let [width, height, scale] = viewport;
        println!(
            "iris-seek: {} {} {} {} {width} {height} {scale} {decoder} {} {} {} {} {} {} {}",
            self.nonce,
            self.delay.as_millis(),
            cfg!(debug_assertions),
            std::env::consts::ARCH,
            self.origin.as_micros(),
            position.as_micros(),
            entered.as_micros(),
            forwarded.as_micros(),
            applied.as_micros(),
            target.as_micros(),
            elapsed.as_micros(),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
