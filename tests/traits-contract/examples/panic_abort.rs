// The parent process checks the marker and status, not rustc's panicking text.
use ax::{boxed::Box as DomainBox, vec::Vec};
use kernel::{AllocError, AllocGoal, Allocate, LiveBlock, Release};

struct Reject {
    panic_on_drop: bool,
}

impl Drop for Reject {
    fn drop(&mut self) {
        if self.panic_on_drop {
            panic!("owned-allocator-drop");
        }
    }
}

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
    std::panic::set_hook(Box::new(|info| eprintln!("panic-adapter-refusal: {info}")));
    // With unwinding accidentally enabled this would exit 42, not abort.
    let owner_drop = std::env::args().nth(1).as_deref() == Some("allocator-drop");
    let caught = std::panic::catch_unwind(|| {
        let endpoint = Reject {
            panic_on_drop: owner_drop,
        };
        if owner_drop {
            let _ = DomainBox::new_in(1_u8, endpoint);
        } else {
            eprintln!("direct-caller-line={}", line!() + 1);
            Vec::new_in(endpoint).push(1_u8);
        }
    });
    std::process::exit(if caught.is_err() { 42 } else { 0 });
}
