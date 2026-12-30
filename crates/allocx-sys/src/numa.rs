//! Linux LP64 first-touch policy installation and single-page placement observations.
mod linux;

pub use linux::{InstallError, Placement, QueryError};
