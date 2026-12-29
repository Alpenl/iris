//! Experimental read-only viewers. The host retains the resource identity,
//! revision, grant and window. A callback only receives the current byte range.
use super::{CHUNK_LIMIT, Id, WireU64};
use crate::{validate_single_line, validate_text};
use serde::{Deserialize, Serialize};

/// Limits apply to one user action, including the first block.
pub const VIEWER_MAX_READS: usize = 8;
pub const VIEWER_MAX_BYTES: usize = 4 * CHUNK_LIMIT;

/// One inert viewer contribution. Only a user-confirmed selection can be opened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewerSpec {
    /// Explicit opt-in to experiment 1.
    pub experiment: u8,
    /// Up to 16 distinct lowercase ASCII alphanumeric suffixes without dots.
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Exact initial bytes (1–32), encoded as lowercase hexadecimal.
    #[serde(default)]
    pub magic_hex: Option<String>,
}

impl ViewerSpec {
    // An omitted contribution keeps the old wire shape. An explicit null
    // would disappear on serialization and fail the host's exact key check.
    pub(super) fn deserialize_declared<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Self>, D::Error> {
        // A derived struct can also decode a positional array. A public
        // declaration must be a map with the exact, named opt-in field.
        struct Declaration;
        impl<'de> serde::de::Visitor<'de> for Declaration {
            type Value = ViewerSpec;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a viewer declaration object")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                map: M,
            ) -> Result<Self::Value, M::Error> {
                ViewerSpec::deserialize(serde::de::value::MapAccessDeserializer::new(map))
            }
        }
        deserializer.deserialize_map(Declaration).map(Some)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.experiment != 1 {
            return Err("unsupported viewer experiment");
        }
        if self.extensions.is_empty() && self.magic_hex.is_none() {
            return Err("viewer requires extensions or magic_hex");
        }
        if self.extensions.len() > 16 {
            return Err("too many viewer extensions");
        }
        for (index, extension) in self.extensions.iter().enumerate() {
            if !(1..=16).contains(&extension.len())
                || !extension
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                || self.extensions[..index].contains(extension)
            {
                return Err("invalid or duplicate viewer extension");
            }
        }
        if let Some(hex) = &self.magic_hex
            && (!(2..=64).contains(&hex.len())
                || !hex.len().is_multiple_of(2)
                || !hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')))
        {
            return Err("invalid viewer magic_hex");
        }
        Ok(())
    }

    /// Bytes needed from an independently authorized host read for matching.
    pub fn prefix_len(&self) -> usize {
        self.magic_hex
            .as_ref()
            .map_or(0, |hex| hex.len().min(64) / 2)
    }

    /// A declared prefix takes precedence over a suffix, including on an
    /// extensionless item. An absent or truncated prefix cannot match by name.
    pub fn matches(&self, extension: Option<&str>, prefix: &[u8]) -> bool {
        if self.validate().is_err() {
            return false;
        }
        let Some(hex) = &self.magic_hex else {
            return extension.is_some_and(|ext| {
                self.extensions
                    .iter()
                    .any(|candidate| candidate.eq_ignore_ascii_case(ext))
            });
        };
        let Some(bytes) = prefix.get(..self.prefix_len()) else {
            return false;
        };
        const HEX: &[u8; 16] = b"0123456789abcdef";
        hex.as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .zip(bytes)
            .all(|(pair, &byte)| *pair == [HEX[(byte >> 4) as usize], HEX[(byte & 15) as usize]])
    }
}

/// The first block starts at offset zero. Each accepted Read receives a
/// fresh request ID and Blob. Only the host knows the source or its location.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewerInput {
    pub request_id: Id,
    pub size: WireU64,
    pub offset: WireU64,
    pub blob: Id,
    pub len: u32,
    /// The requested stable item, unchanged across blocks of one operation.
    #[serde(default)]
    pub locator: Option<String>,
}

fn validate_locator(key: &str) -> Result<(), &'static str> {
    if !(1..=128).contains(&key.len())
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err("invalid viewer locator");
    }
    Ok(())
}

fn validate_range(offset: WireU64, len: u32, size: WireU64) -> Result<(), &'static str> {
    if !(1..=CHUNK_LIMIT).contains(&(len as usize))
        || offset
            .0
            .checked_add(u64::from(len))
            .is_none_or(|end| end > size.0)
    {
        return Err("invalid viewer byte range");
    }
    Ok(())
}

impl ViewerInput {
    pub fn validate(&self) -> Result<(), &'static str> {
        if [self.request_id, self.blob]
            .iter()
            .any(|id| id.0 == 0 || id.0 > i64::MAX as u64)
        {
            return Err("invalid viewer request or Blob handle");
        }
        if let Some(key) = &self.locator {
            validate_locator(key)?;
        }
        validate_range(self.offset, self.len, self.size)
    }
}

/// Exactly one result is permitted per callback. Only Display commits a view.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ViewerResult {
    /// Request a bounded continuation on the same authorized resource.
    Read { offset: WireU64, len: u32 },
    /// Literal text. Navigation keys are interpreted only by this viewer.
    Display {
        title: String,
        text: String,
        locator: String,
        #[serde(default)]
        previous: Option<String>,
        #[serde(default)]
        next: Option<String>,
    },
}

impl ViewerResult {
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Read { offset, len } => validate_range(*offset, *len, WireU64(u64::MAX)),
            Self::Display {
                title,
                text,
                locator,
                previous,
                next,
            } => {
                validate_single_line(title, 128)?;
                validate_text(text, 32 * 1024)?;
                if title.trim().is_empty() || text.trim().is_empty() {
                    return Err("viewer title and text must be nonblank");
                }
                validate_locator(locator)?;
                for neighbor in [previous, next].into_iter().flatten() {
                    validate_locator(neighbor)?;
                    if neighbor == locator {
                        return Err("viewer navigation cannot target the current item");
                    }
                }
                if previous.is_some() && previous == next {
                    return Err("viewer navigation keys must differ");
                }
                Ok(())
            }
        }
    }

    /// Check the requested range or exact target. The host separately enforces
    /// request identity, grant scope, lifetime, byte budget and read count.
    pub fn validate_for(&self, input: &ViewerInput) -> Result<(), &'static str> {
        input.validate()?;
        match self {
            Self::Read { offset, len } => validate_range(*offset, *len, input.size),
            Self::Display { locator, .. } => {
                self.validate()?;
                if input.locator.as_ref().is_some_and(|key| key != locator) {
                    return Err("viewer returned a different locator");
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests;
