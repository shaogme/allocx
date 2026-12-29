mod checkpoint;
mod network;

use checkpoint::Checkpoint;
use std::{env::args_os, process::ExitCode};

fn main() -> ExitCode {
    match Checkpoint::run(args_os().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("checkpoint: {e}");
            ExitCode::FAILURE
        }
    }
}
