//! Synthetic, pre-paired objects only. No paths, origin URLs, settings,
//! permissions, raw media or notebook body can enter these four projections.
use super::{Error, Id, Space, id};
use iris_app::account::sync::{Category, Key, Record, Value};
use iris_base::text::zeroize_bytes;
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use std::rc::Rc;

pub(super) const CATEGORIES: [Category; 4] = [
    Category::Favorite,
    Category::Bookmark,
    Category::NamedList,
    Category::Progress,
];

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) enum Body {
    Favorite {
        present: bool,
    },
    Bookmark {
        revision: Id,
        media: Id,
        millis: u64,
        label: String,
    },
    NamedList {
        revision: Id,
        title: String,
        entries: Vec<(Id, Id)>,
    },
    Progress {
        session: Id,
        millis: u64,
    },
}

impl Body {
    fn value(&self) -> (Category, Option<Value>) {
        match self {
            Self::Favorite { present } => (Category::Favorite, present.then_some(Value::Favorite)),
            Self::Bookmark { revision, .. } => {
                (Category::Bookmark, Some(Value::Bookmark(*revision)))
            }
            Self::NamedList { revision, .. } => {
                (Category::NamedList, Some(Value::NamedList(*revision)))
            }
            Self::Progress { session, millis } => (
                Category::Progress,
                Some(Value::Progress {
                    session: *session,
                    millis: *millis,
                }),
            ),
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Document {
    pub object: Id,
    pub body: Body,
}

impl Document {
    pub fn samples(first: bool) -> [Self; 4] {
        [
            Self {
                object: id(11),
                body: Body::Favorite { present: true },
            },
            Self {
                object: id(12),
                body: Body::Bookmark {
                    revision: id(21),
                    media: id(11),
                    millis: 10_000,
                    label: "Sample marker".into(),
                },
            },
            Self {
                object: id(13),
                body: Body::NamedList {
                    revision: id(22),
                    title: "Repeat twice".into(),
                    entries: vec![(id(31), id(11)), (id(32), id(11))],
                },
            },
            Self {
                object: id(14),
                body: Body::Progress {
                    session: id(if first { 41 } else { 42 }),
                    millis: if first { 3_600_000 } else { 300_000 },
                },
            },
        ]
    }

    pub fn record(&self) -> Record {
        let (category, value) = self.body.value();
        Record {
            key: Key {
                category,
                id: self.object,
            },
            value,
        }
    }
}

/// Local fixture custody only. Trusted-device approval and the user's
/// recovery copy share this in-process key. The simulated service cannot
/// access it. There is no network key distribution or recovery protocol.
#[derive(Clone)]
pub(super) struct DeviceKey(Rc<LessSafeKey>);

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Sealed {
    pub sender: Id,
    pub object: Id,
    pub base: Option<Id>,
    pub change: Id,
    pub revision: Id,
    pub deleted: bool,
    nonce: [u8; NONCE_LEN],
    ciphertext: Vec<u8>,
}

impl Sealed {
    fn aad(&self, space: Space) -> Result<Aad<Vec<u8>>, Error> {
        serde_json::to_vec(&(
            space.service,
            space.account,
            space.space,
            self.sender,
            self.object,
            self.base,
            self.change,
            self.revision,
            self.deleted,
        ))
        .map(Aad::from)
        .map_err(|_| Error::Unavailable)
    }

    pub fn active_bytes(&self) -> u64 {
        if self.deleted {
            0
        } else {
            (self.ciphertext.len() + NONCE_LEN) as u64
        }
    }
}

impl DeviceKey {
    pub fn new() -> Result<Self, Error> {
        let mut bytes = [0; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| Error::Unavailable)?;
        let unbound = UnboundKey::new(&AES_256_GCM, &bytes);
        zeroize_bytes(&mut bytes);
        Ok(Self(Rc::new(LessSafeKey::new(
            unbound.map_err(|_| Error::Unavailable)?,
        ))))
    }

    pub fn seal(
        &self,
        space: Space,
        sender: Id,
        doc: &Document,
        base: Option<Id>,
        change: Id,
        revision: Id,
    ) -> Result<Sealed, Error> {
        let mut nonce = [0; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| Error::Unavailable)?;
        let mut entry = Sealed {
            sender,
            object: doc.object,
            base,
            change,
            revision,
            deleted: doc.record().value.is_none(),
            nonce,
            ciphertext: serde_json::to_vec(doc).map_err(|_| Error::Unavailable)?,
        };
        self.0
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                entry.aad(space)?,
                &mut entry.ciphertext,
            )
            .map_err(|_| Error::Unavailable)?;
        Ok(entry)
    }

    pub fn open(&self, space: Space, entry: &Sealed) -> Result<Document, Error> {
        let mut bytes = entry.ciphertext.clone();
        let clear = self
            .0
            .open_in_place(
                Nonce::assume_unique_for_key(entry.nonce),
                entry.aad(space)?,
                &mut bytes,
            )
            .map_err(|_| Error::WrongTarget)?;
        let doc = serde_json::from_slice::<Document>(clear);
        zeroize_bytes(&mut bytes);
        let doc = doc.map_err(|_| Error::WrongTarget)?;
        if doc.object != entry.object || doc.record().value.is_none() != entry.deleted {
            return Err(Error::WrongTarget);
        }
        Ok(doc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::account::trial::{Provider, subject};

    #[test]
    fn documents_round_trip_only_in_the_approved_space_and_revision() {
        let key = DeviceKey::new().unwrap();
        let other = DeviceKey::new().unwrap();
        let space = subject(Provider::Google);
        for doc in Document::samples(true) {
            let mut row = key.seal(space, id(1), &doc, None, id(2), id(3)).unwrap();
            let text = String::from_utf8_lossy(&row.ciphertext);
            assert!(!text.contains("Sample marker") && !text.contains("Repeat twice"));
            assert!(key.open(space, &row).unwrap() == doc);
            assert!(other.open(space, &row).is_err());
            assert!(key.open(subject(Provider::GitHub), &row).is_err());
            row.revision = id(4);
            assert!(key.open(space, &row).is_err());
            row.revision = id(3);
            row.ciphertext[0] ^= 1;
            assert!(key.open(space, &row).is_err());
        }
    }
}
