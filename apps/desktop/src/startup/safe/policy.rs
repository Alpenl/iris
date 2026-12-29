//! The record counts outstanding ordinary starts, not process exits. Never
//! include an input, device identifier, timestamp or session identifier.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Record {
    Ready,
    First,
    Repeated,
}

impl Record {
    pub(super) fn decode(bytes: Option<&[u8]>) -> Option<Self> {
        match bytes {
            None => Some(Self::Ready),
            Some(bytes) => [Self::Ready, Self::First, Self::Repeated]
                .into_iter()
                .find(|record| record.bytes() == bytes),
        }
    }

    pub(super) fn bytes(self) -> &'static [u8] {
        match self {
            Self::Ready => b"iris-next-start-v1\n0\n",
            Self::First => b"iris-next-start-v1\n1\n",
            Self::Repeated => b"iris-next-start-v1\n2\n",
        }
    }

    pub(super) fn offer(self) -> bool {
        self == Self::Repeated
    }

    pub(super) fn begin(self) -> Self {
        match self {
            Self::Ready => Self::First,
            Self::First | Self::Repeated => Self::Repeated,
        }
    }
}

#[cfg(test)]
mod tests;
