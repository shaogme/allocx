mod allocation;
mod cause;

pub use cause::{PanicCause, Role, Unit};

use core::{
    convert::Infallible,
    fmt::{self, Display, Formatter},
};

/// A short static operation name, not a place to put input data or file names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Site(&'static str);

impl Site {
    /// Accepts 1–80 ASCII letters, digits or characters in `_:!`. A library
    /// adapter should construct its label in a const context so typos fail to compile.
    ///
    /// # Panics
    /// Panics if the name is empty, too long, or contains other characters.
    pub const fn new(name: &'static str) -> Self {
        let bytes = name.as_bytes();
        assert!(
            !bytes.is_empty() && bytes.len() <= 80,
            "invalid panic site length"
        );
        let mut index = 0;
        while index < bytes.len() {
            let byte = bytes[index];
            assert!(
                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':' | b'!'),
                "invalid panic site character"
            );
            index += 1;
        }
        Self(name)
    }

    /// Returns the operation name exactly as supplied by the adapter.
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

/// A bounded diagnostic independent of the originating error's lifetime and
/// payload. Field layout and rendered text are not stable machine interfaces.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PanicReport {
    site: Site,
    cause: PanicCause,
}

impl PanicReport {
    /// Captures the operation and a finite failure projection.
    pub const fn new(site: Site, cause: PanicCause) -> Self {
        Self { site, cause }
    }

    /// Returns the operation that converted a recoverable failure to panic.
    pub const fn site(self) -> Site {
        self.site
    }

    /// Returns the finite cause, without borrowing the original error.
    pub const fn cause(self) -> PanicCause {
        self.cause
    }
}

impl Display for PanicReport {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "allocx: {}: {}", self.site.as_str(), self.cause)
    }
}

/// Projects an error into copied diagnostic data, without taking its resources.
/// Built-in implementations only copy facts. External implementations are user
/// code and may allocate, panic or select inaccurate or sensitive codes.
pub trait DescribePanic {
    /// Describes this failure without transferring its recovery payload.
    fn panic_cause(&self) -> PanicCause;
}

impl PanicReport {
    /// Raises the library panic after the caller has disposed of its owned failure
    /// resources. No assertion is made about allocation inside the panic machinery.
    #[cold]
    #[inline(never)]
    #[track_caller]
    pub fn raise(self) -> ! {
        panic!("{self}")
    }

    /// Returns the success value, or projects and drops the error before raising.
    /// This drops only the error: an adapter that owns other failure resources
    /// (for example an iterator tail) must release them before calling [`Self::raise`].
    #[inline]
    #[track_caller]
    pub fn or_raise<T, E: DescribePanic>(result: Result<T, E>, site: Site) -> T {
        match result {
            Ok(value) => value,
            Err(error) => fail(error, site),
        }
    }
}

#[cold]
#[inline(never)]
#[track_caller]
fn fail<E: DescribePanic>(error: E, site: Site) -> ! {
    let report = PanicReport::new(site, error.panic_cause());
    drop(error);
    report.raise()
}

impl DescribePanic for Infallible {
    fn panic_cause(&self) -> PanicCause {
        match *self {}
    }
}
