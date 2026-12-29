//! Playback identity and review identity are independent. Closing the panel
//! revokes a picker response even when playback continues on the same file.
use crate::startup::Mode;
use iris_app::LoadId;
use iris_base::rt::CancelToken;

pub(super) struct Access {
    owner: LoadId,
    pub(super) normal: bool,
    pub(super) token: CancelToken,
}

impl Access {
    pub(super) fn new(owner: LoadId, mode: Mode) -> Self {
        Self {
            owner,
            normal: mode == Mode::Normal,
            token: CancelToken::new(),
        }
    }

    pub(super) fn permits(&self, owner: LoadId, mode: Mode, token: &CancelToken) -> bool {
        self.normal
            && mode == Mode::Normal
            && self.owner == owner
            && self.token.same_token(token)
            && !token.is_cancelled()
    }
}

impl Drop for Access {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::Player;

    #[test]
    fn a_late_dialog_or_reopened_file_cannot_reuse_reviewed_text() {
        let mut player = Player::default();
        let first = player.open("same.mkv".into()).unwrap().id();
        let review = Access::new(first, Mode::Normal);
        let pending = review.token.clone();
        assert!(review.permits(first, Mode::Normal, &pending));
        let other = Access::new(first, Mode::Normal);
        assert!(!other.permits(first, Mode::Normal, &pending));
        let next = player.open("same.mkv".into()).unwrap().id();
        assert!(!review.permits(next, Mode::Normal, &pending));
        drop(review);
        assert!(pending.is_cancelled());
        assert!(!other.token.is_cancelled());
    }

    #[test]
    fn both_the_review_and_the_current_window_must_allow_disclosure() {
        let owner = Player::default().open("review.mkv".into()).unwrap().id();
        let normal = Access::new(owner, Mode::Normal);
        let safe = Access::new(owner, Mode::Safe);
        assert!(!normal.permits(owner, Mode::Safe, &normal.token));
        assert!(!safe.permits(owner, Mode::Normal, &safe.token));
        assert!(!safe.permits(owner, Mode::Safe, &safe.token));
        #[cfg(feature = "devtools")]
        {
            let private = Access::new(owner, Mode::Private);
            assert!(!private.permits(owner, Mode::Normal, &private.token));
            assert!(!normal.permits(owner, Mode::Private, &normal.token));
        }
        normal.token.cancel();
        assert!(!normal.permits(owner, Mode::Normal, &normal.token));
    }
}
