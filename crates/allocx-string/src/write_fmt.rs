use core::{
    error::Error,
    fmt::{self, Display, Formatter, Write},
};

use allocx_core::{Release, ReserveError, typed::ReservePolicy};

use crate::String;

#[cfg(test)]
use allocx_testkit::{ModelAllocator, ModelConfig};

/// The reason that a formatted append failed, independent of its progress.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum WriteFmtCause {
    /// Formatting returned an error without a storage failure in the writer.
    Format,
    /// The first failed reservation for a complete UTF-8 fragment.
    Reserve(ReserveError),
}

/// A failed formatted append. The string still contains all complete fragments
/// written before the failure, in addition to its original contents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WriteFmtError {
    cause: WriteFmtCause,
    original_len: usize,
    appended_bytes: usize,
}

impl WriteFmtError {
    /// Returns the first storage failure, or a formatting error if none was observed.
    pub const fn cause(&self) -> WriteFmtCause {
        self.cause
    }

    /// Returns the string's byte length at the start of the append.
    pub const fn original_len(&self) -> usize {
        self.original_len
    }

    /// Returns the number of UTF-8 bytes committed by this call, not a character count.
    pub const fn appended_bytes(&self) -> usize {
        self.appended_bytes
    }
}

impl Display for WriteFmtError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "formatting stopped after {} appended bytes: ",
            self.appended_bytes
        )?;
        match self.cause {
            WriteFmtCause::Format => f.write_str("formatter returned an error"),
            WriteFmtCause::Reserve(error) => error.fmt(f),
        }
    }
}

impl Error for WriteFmtError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match &self.cause {
            WriteFmtCause::Format => None,
            WriteFmtCause::Reserve(error) => Some(error),
        }
    }
}

// fmt::Error cannot carry the reason. Keep it in a per-call writer, never in String.
pub(crate) struct FmtSink<'a, A: Release> {
    dst: &'a mut String<A>,
    first: Option<ReserveError>,
    policy: ReservePolicy,
}

impl<A: Release> Write for FmtSink<'_, A> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if self.first.is_some() {
            return Err(fmt::Error);
        }
        self.dst
            .try_push_str_with(text, self.policy)
            .map_err(|error| {
                self.first = Some(error);
                fmt::Error
            })
    }
}

impl<'a, A: Release> FmtSink<'a, A> {
    pub(crate) fn append(
        dst: &'a mut String<A>,
        args: fmt::Arguments<'_>,
        policy: ReservePolicy,
    ) -> Result<(), WriteFmtError> {
        let start = dst.len();
        let mut sink = Self {
            dst,
            first: None,
            policy,
        };
        let result = fmt::write(&mut sink, args);
        sink.finish(start, result)
    }

    fn finish(self, original_len: usize, result: fmt::Result) -> Result<(), WriteFmtError> {
        let cause = match (self.first, result) {
            (Some(error), _) => WriteFmtCause::Reserve(error),
            (None, Err(_)) => WriteFmtCause::Format,
            (None, Ok(())) => return Ok(()),
        };
        Err(WriteFmtError {
            cause,
            original_len,
            appended_bytes: self.dst.len() - original_len,
        })
    }
}

#[cfg(test)]
#[test]
fn capacity_overflow_is_not_collapsed_into_format_or_allocation_failure() {
    let model = ModelAllocator::new(ModelConfig {
        region_bytes: 32,
        max_alignment: 8,
        max_metadata_records: 2,
    })
    .expect("fixture");
    let mut text = String::new_in(model);
    // Seed the same error slot without creating an impossibly large &str.
    let first = text.try_reserve(usize::MAX).err();
    let sink = FmtSink {
        dst: &mut text,
        first,
        policy: ReservePolicy::grow_exact(),
    };
    let error = sink.finish(0, Ok(())).expect_err("latched overflow");
    assert_eq!(
        error.cause(),
        WriteFmtCause::Reserve(ReserveError::CapacityOverflow)
    );
    assert_eq!(error.appended_bytes(), 0);
}
