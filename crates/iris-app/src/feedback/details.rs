//! Optional feedback content is scoped to one editor. It is deliberately
//! neither serializable nor printable as a diagnostic.
#[derive(Default)]
pub struct FeedbackDetails {
    email: Option<String>,
    pub environment: bool,
}

impl FeedbackDetails {
    pub const MAX_EMAIL_BYTES: usize = 254;

    pub fn email(&self) -> Option<&str> {
        self.email.as_deref()
    }

    /// A plain reply address only. Do not accept display names, lists, URLs,
    /// quoted strings or mail headers. No lookup or delivery is attempted.
    pub fn attach_email(&mut self, input: &str) -> bool {
        if self.email.is_some() || input.len() > Self::MAX_EMAIL_BYTES {
            return false;
        }
        let Some((name, domain)) = input.split_once('@') else {
            return false;
        };
        if !(1..=64).contains(&name.len())
            || name.starts_with('.')
            || name.ends_with('.')
            || name.contains("..")
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
            || !domain.contains('.')
            || domain.split('.').any(|part| {
                !(1..=63).contains(&part.len())
                    || part.starts_with('-')
                    || part.ends_with('-')
                    || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            || domain
                .rsplit('.')
                .next()
                .is_none_or(|tld| tld.len() < 2 || tld.bytes().all(|b| b.is_ascii_digit()))
        {
            return false;
        }
        self.email = Some(input.to_owned());
        true
    }

    pub fn remove_email(&mut self) {
        self.email = None;
    }

    pub fn environment_text() -> String {
        format!(
            "Iris {} · {}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS
        )
    }

    pub(super) fn append_to(&self, text: &mut String, english: bool) {
        if let Some(email) = self.email() {
            text.push_str(if english {
                "\n\nContact email\n"
            } else {
                "\n\n联系邮箱\n"
            });
            text.push_str(email);
        }
        if self.environment {
            text.push_str(if english {
                "\n\nVersion and platform\n"
            } else {
                "\n\n版本与平台\n"
            });
            text.push_str(&Self::environment_text());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        FeedbackPreview,
        diagnostics::{Diagnostics, Fault, Scope},
    };

    #[test]
    fn malformed_or_oversized_contact_is_never_partially_attached_or_replaced() {
        let mut details = FeedbackDetails::default();
        for bad in [
            "",
            "@example.invalid",
            "a@b",
            "a@.invalid",
            "a@x..invalid",
            "a@-x.invalid",
            "a@x-.invalid",
            "a@127.0.0.1",
            "a@example.invalid.",
            " a@example.invalid",
            "a@@example.invalid",
            "a..b@example.invalid",
            ".a@example.invalid",
            "a@example.invalid\nbcc:a",
            "a@example.invalid?subject=value",
            "a@example.invalid,other",
            "A <a@example.invalid>",
            "mailto:a@example.invalid",
            "a@example.invalid\u{202e}",
            &format!("{}@example.invalid", "a".repeat(65)),
            &format!("a@{}.invalid", "a".repeat(64)),
        ] {
            assert!(!details.attach_email(bad));
            assert!(details.email().is_none());
        }
        let address = format!(
            "{}@{}.{}.{}.invalid",
            "a".repeat(64),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(53)
        );
        assert_eq!(address.len(), FeedbackDetails::MAX_EMAIL_BYTES);
        assert!(!details.attach_email(&format!("{address}x")));
        assert!(details.attach_email(&address));
        assert!(!details.attach_email("new@example.invalid"));
        assert_eq!(details.email(), Some(address.as_str()));
        details.remove_email();
        assert!(details.email().is_none());
    }

    #[test]
    fn review_freezes_only_confirmed_details_and_never_promotes_them_to_drafts() {
        let mut owner = Diagnostics::new(Scope::Normal);
        owner.record_error(Fault::Open);
        for english in [false, true] {
            let mut d = FeedbackDetails::default();
            let author = "  Contact email 联系邮箱  🎬  ";
            let address = "A.tag+feedback@example.invalid";
            for (contact, environment) in [
                (false, false),
                (true, false),
                (true, true),
                (false, true),
                (false, false),
            ] {
                if contact && d.email().is_none() {
                    assert!(d.attach_email(address));
                } else if !contact {
                    d.remove_email();
                }
                d.environment = environment;
                let mut review =
                    FeedbackPreview::with_details(author, &d, &owner, english).unwrap();
                let before = review.text().to_owned();
                assert_eq!(before.contains(address), contact);
                assert_eq!(
                    before.contains(&FeedbackDetails::environment_text()),
                    environment
                );
                assert_eq!(before == author, !contact && !environment);
                assert!(review.include_errors_localized(&owner, english));
                assert_eq!(review.before_counts(), before);
                assert_eq!(review.author(), author);
                assert!(review.text().ends_with("player open 1\n"));
            }
        }
    }
}
