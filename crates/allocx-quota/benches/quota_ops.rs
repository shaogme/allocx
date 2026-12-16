//! Quota accounting, contention and rejection. See quota/README.md for units.

#[cfg(all(
    target_os = "linux",
    target_has_atomic = "ptr",
    any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "quota/suite.rs"]
mod suite;

#[cfg(all(
    target_os = "linux",
    target_has_atomic = "ptr",
    any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
))]
use std::io::Result;

#[cfg(all(
    target_os = "linux",
    target_has_atomic = "ptr",
    any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
))]
fn main() -> Result<()> {
    suite::Suite::run()
}

#[cfg(not(all(
    target_os = "linux",
    target_has_atomic = "ptr",
    any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
)))]
fn main() {
    eprintln!("quota_ops requires a Linux target with ShardedQuota and SharedBook support");
}
