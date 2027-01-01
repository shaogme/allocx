use core::{
    error::Error,
    fmt::{self, Debug, Display, Formatter},
};

use super::{String, WriteFmtError};
use allocx_core::Release;

#[cfg(feature = "panic-api")]
use super::WriteFmtCause;
#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicCause};

#[cfg(feature = "serde")]
use serde::{
    Deserializer,
    de::{DeserializeSeed, Error as DeError, Visitor},
};

/// A fresh formatting operation stopped. The partial text still owns its allocator.
pub struct FormatBuildError<A: Release> {
    partial: String<A>,
    error: WriteFmtError,
}

impl<A: Release> FormatBuildError<A> {
    pub(super) fn new(partial: String<A>, error: WriteFmtError) -> Self {
        Self { partial, error }
    }

    /// Describes the first failure and the exact number of committed UTF-8 bytes.
    pub const fn error(&self) -> WriteFmtError {
        self.error
    }

    /// Borrows every complete fragment written before the failure.
    pub const fn partial(&self) -> &String<A> {
        &self.partial
    }

    /// Recovers both the partially built string and its original diagnostic.
    pub fn into_parts(self) -> (String<A>, WriteFmtError) {
        (self.partial, self.error)
    }
}

impl<A: Release> Display for FormatBuildError<A> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.error, f)
    }
}

impl<A: Release> Debug for FormatBuildError<A> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("FormatBuildError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl<A: Release> Error for FormatBuildError<A> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.error)
    }
}

/// A seed that deserializes a string with an explicit allocator handle.
#[cfg(feature = "serde")]
pub struct StringDeserializeSeed<A: Release> {
    allocator: A,
}

#[cfg(feature = "serde")]
struct StringVisitor<A: Release> {
    allocator: A,
}

#[cfg(feature = "serde")]
impl<A: Release> StringDeserializeSeed<A> {
    /// Creates a string seed that owns the supplied allocator handle.
    pub const fn new(allocator: A) -> Self {
        Self { allocator }
    }
}

#[cfg(feature = "serde")]
impl<'de, A: Release> DeserializeSeed<'de> for StringDeserializeSeed<A> {
    type Value = String<A>;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_str(StringVisitor {
            allocator: self.allocator,
        })
    }
}

#[cfg(feature = "serde")]
impl<'de, A: Release> Visitor<'de> for StringVisitor<A> {
    type Value = String<A>;

    fn expecting(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("a string")
    }

    fn visit_str<E>(self, text: &str) -> Result<Self::Value, E>
    where
        E: DeError,
    {
        String::try_from_str_in(text, self.allocator).map_err(<E as DeError>::custom)
    }
}

#[cfg(feature = "panic-api")]
impl<A: Release> DescribePanic for FormatBuildError<A> {
    fn panic_cause(&self) -> PanicCause {
        let error = self.error();
        let reserve = match error.cause() {
            WriteFmtCause::Format => None,
            WriteFmtCause::Reserve(cause) => Some(cause),
        };
        PanicCause::format(error.original_len(), error.appended_bytes(), reserve)
    }
}
