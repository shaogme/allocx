use core::fmt::{self, Display, Formatter};

use crate::{AllocErrorKind, ErrorCause, ErrorFlags, ReserveError};

const fn name(kind: AllocErrorKind) -> &'static str {
    match kind {
        AllocErrorKind::Exhausted => "exhausted",
        AllocErrorKind::UnsupportedLayout => "unsupported-layout",
        AllocErrorKind::QuotaExceeded => "quota-exceeded",
        AllocErrorKind::MetadataExhausted => "metadata-exhausted",
        AllocErrorKind::WouldBlock => "would-block",
        AllocErrorKind::CorruptState => "corrupt-state",
        AllocErrorKind::Backend => "backend",
    }
}

struct Cause(ErrorCause);

impl Display for Cause {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(name(self.0.kind()))?;
        if let Some(backend) = self.0.backend() {
            write!(
                f,
                "(domain={},code={})",
                backend.domain().value(),
                backend.code()
            )?;
        }
        Ok(())
    }
}

struct Flags(ErrorFlags);

impl Display for Flags {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut remaining = self.0.bits();
        let mut separator = "";
        f.write_str("{")?;
        for kind in [
            AllocErrorKind::Exhausted,
            AllocErrorKind::UnsupportedLayout,
            AllocErrorKind::QuotaExceeded,
            AllocErrorKind::MetadataExhausted,
            AllocErrorKind::WouldBlock,
            AllocErrorKind::CorruptState,
            AllocErrorKind::Backend,
        ] {
            let flag = kind.flag();
            if self.0.contains(flag) {
                f.write_str(separator)?;
                f.write_str(name(kind))?;
                separator = ",";
                remaining &= !flag.bits();
            }
        }
        if remaining != 0 {
            write!(f, "{separator}{remaining:#x}")?;
        }
        f.write_str("}")
    }
}

pub(super) struct Reserve(ReserveError);

impl Reserve {
    pub(super) const fn new(error: ReserveError) -> Self {
        Self(error)
    }
}

impl Display for Reserve {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.0 {
            ReserveError::CapacityOverflow => f.write_str("capacity-overflow"),
            ReserveError::GrantCeilingTooSmall {
                requested_bytes,
                max_bytes,
            } => write!(
                f,
                "grant-ceiling-too-small requested_bytes={requested_bytes} max_bytes={max_bytes}"
            ),
            ReserveError::Alloc(error) => write!(
                f,
                "allocation first={} final={} flags={} failures={} truncated={}",
                Cause(error.first_cause()),
                Cause(error.final_cause()),
                Flags(error.flags()),
                error.failure_count(),
                error.context_truncated()
            ),
        }
    }
}
