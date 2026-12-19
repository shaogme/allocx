// The parent process checks the marker and status, not rustc's panicking text.
use ax::vec::Vec;
use kernel::{AllocError, AllocGoal, Allocate, LiveBlock, Release};

struct Reject;

// SAFETY: never produces a block or changes state.
unsafe impl Allocate for Reject {
    fn try_allocate(&self, _: AllocGoal) -> Result<LiveBlock, AllocError> {
        Err(AllocError::exhausted())
    }
}

// SAFETY: no block can have been issued by this domain.
unsafe impl Release for Reject {
    unsafe fn release(&self, _: LiveBlock) {}
}

fn main() {
    std::panic::set_hook(Box::new(|_| eprintln!("panic-adapter-refusal")));
    // With unwinding accidentally enabled this would exit 42, not abort.
    let caught = std::panic::catch_unwind(|| Vec::new_in(Reject).push(1_u8));
    std::process::exit(if caught.is_err() { 42 } else { 0 });
}
