//! Untimed control-block accounting and refusal recovery, no std substitute.

#[cfg(target_has_atomic = "ptr")]
mod audit;

#[cfg(target_has_atomic = "ptr")]
use std::process::ExitCode;

#[cfg(target_has_atomic = "ptr")]
use audit::Audit;

#[cfg(target_has_atomic = "ptr")]
fn main() -> ExitCode {
    match Audit::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_has_atomic = "ptr"))]
fn main() {
    panic!("allocx-arc requires target_has_atomic = ptr");
}
