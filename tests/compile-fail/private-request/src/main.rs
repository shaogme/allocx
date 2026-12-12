use core::alloc::Layout;

use allocx_core::AllocRequest;

fn main() {
    let layout = match Layout::from_size_align(8, 8) {
        Ok(layout) => layout,
        Err(_) => return,
    };
    let _request = AllocRequest { layout };
}
