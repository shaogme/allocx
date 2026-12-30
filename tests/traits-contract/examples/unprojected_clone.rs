//! Fallible cloning of opaque errors works, but a panic adapter cannot invent their cause.
use ax::{PanicClone, core::TryClone};

struct Opaque;
struct Local;

impl TryClone for Local {
    type Error = Opaque;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        Err(Opaque)
    }
}

fn requires_clone<T: Clone>() {}

fn main() {
    let _ = Local.try_clone();
    requires_clone::<PanicClone<Local>>();
}
