mod ingest;

use ingest::Ingest;
use std::{
    env::args_os,
    io::{self, Write},
    process::ExitCode,
};

fn run() -> io::Result<()> {
    let mut args = args_os().skip(1);
    let n = match (args.next(), args.next()) {
        (None, None) => 171,
        (Some(flag), Some(n)) if flag == "--rows" && args.next().is_none() => n
            .to_str()
            .ok_or_else(|| io::Error::other("expected a UTF-8 count"))?
            .parse::<u64>()
            .map_err(|_| io::Error::other("expected an integer row count"))?,
        _ => return Err(io::Error::other("usage: bounded-ingest [--rows N]")),
    };
    let mut out = io::stdout().lock();
    Ingest::demonstrate(n, &mut out)?;
    out.flush()
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ingest: {e}");
            ExitCode::FAILURE
        }
    }
}
