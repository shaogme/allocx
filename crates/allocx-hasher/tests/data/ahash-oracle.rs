//! Standalone reference generator. Build separately with only upstream aHash
//! 0.8.12 (default features off). It does not link allocx or its port.
use std::io::{self, Write};

use ahash::RandomState;

#[path = "ahash-cases.rs"]
mod cases;

fn main() -> io::Result<()> {
    let mut out = io::stdout().lock();
    for [a, b, c, d] in cases::Transcript::seeds() {
        let builder = RandomState::with_seeds(a, b, c, d);
        let answers = cases::Transcript::answers(&builder);
        assert_eq!(answers.len(), cases::Transcript::answers_per_seed());
        for answer in answers {
            out.write_all(&answer.to_le_bytes())?;
        }
    }
    Ok(())
}
