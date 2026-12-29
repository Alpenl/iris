//! Run one slice, then let the owning queue rotate the worker to the back.

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Priority {
    Foreground,
    Background,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Pressure {
    Idle,
    Interactive,
    Playback,
}

impl Pressure {
    /// A completed item awaits confirmation and consumes no CPU time.
    pub(crate) fn next_ready(self, jobs: impl Iterator<Item = Option<Priority>>) -> Option<usize> {
        if self == Self::Playback {
            return None;
        }
        let mut candidate = None;
        for (i, job) in jobs.enumerate() {
            match job {
                Some(Priority::Foreground) => return Some(i),
                Some(Priority::Background) if self == Self::Idle && candidate.is_none() => {
                    candidate = Some(i);
                }
                _ => {}
            }
        }
        candidate
    }
}

#[cfg(test)]
mod tests {
    use super::{Pressure::*, Priority::*};

    #[test]
    fn playback_preempts_all_interaction_preempts_background() {
        let queue = [Some(Background), None, Some(Foreground)];
        assert_eq!(Playback.next_ready(queue.into_iter()), None);
        assert_eq!(Interactive.next_ready(queue.into_iter()), Some(2));
        assert_eq!(Idle.next_ready(queue.into_iter()), Some(2));
        assert_eq!(Interactive.next_ready(queue.into_iter().take(2)), None);
        assert_eq!(Idle.next_ready(queue.into_iter().take(2)), Some(0));
    }

    #[test]
    fn rotating_peers_cannot_starve_and_finished_jobs_are_skipped() {
        let mut queue = [(1, Some(Background)), (2, None), (3, Some(Background))];
        for expected in [1, 3, 1, 3] {
            let index = Idle.next_ready(queue.iter().map(|row| row.1)).unwrap();
            assert_eq!(queue[index].0, expected);
            queue[index..].rotate_left(1);
        }
    }
}
