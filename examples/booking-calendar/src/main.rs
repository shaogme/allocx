mod calendar;

use calendar::Day;
use std::{
    env::args_os,
    fs::File,
    io::{self, Read, Write},
    process::ExitCode,
};

const EDITS: &str = include_str!("../fixtures/edits.txt");
const LIMIT: u64 = 8192;

fn run() -> io::Result<()> {
    let mut args = args_os().skip(1);
    let path = args.next();
    if args.next().is_some() {
        return Err(io::Error::other("usage: booking-calendar [edits.txt]"));
    }
    let mut user_input = String::new();
    let input = if let Some(path) = path {
        File::open(path)?
            .take(LIMIT + 1)
            .read_to_string(&mut user_input)?;
        if user_input.len() as u64 > LIMIT {
            return Err(io::Error::other("input exceeds 8192 bytes"));
        }
        &user_input
    } else {
        EDITS
    };
    let mut out = io::stdout().lock();
    Day::run(input, &mut out)?;
    out.flush()
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("calendar: {e}");
            ExitCode::FAILURE
        }
    }
}
