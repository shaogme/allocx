//! Bounded, UTF-8, leftmost-first regular expressions. All storage is explicit.
//! Source, compiler temporaries, program and search scratch have independent lifetimes.
#![doc = include_str!("../README.md")]
#![no_std]
#![forbid(unsafe_code)]

mod compile;
mod cursor;
mod limits;
mod program;
mod scratch;
mod search_plan;
mod storage;
mod syntax;

pub use cursor::{FindCursor, FindIter};
pub use limits::{
    CompileError, CompileLimits, Fault, Limit, PrepareError, PrepareLimits, SearchError,
    StorageStage, Work,
};
pub use program::{ProgramStats, Regex, SearchInput};
pub use scratch::{Mode, Scratch, ScratchLayout};
