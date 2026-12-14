use core::{alloc::Layout, mem::MaybeUninit};

use allocx_arena::{Arena, Bump};
use allocx_buffer::BufferSource;
use allocx_core::AllocRequest;
use allocx_vec::Vec;

fn main() {
    let mut storage = [const { MaybeUninit::uninit() }; 128];
    let layout = match Layout::from_size_align(128, 1) {
        Ok(layout) => layout,
        Err(_) => return,
    };
    let request = match AllocRequest::try_new(layout) {
        Ok(request) => request,
        Err(_) => return,
    };
    let mut arena = match Arena::try_new_in(BufferSource::new(&mut storage), request, Bump) {
        Ok(arena) => arena,
        Err(_) => return,
    };
    let mut _values = Vec::new_in(&arena);
    let _ = _values.try_push(1_u32);
    let _reset = arena.try_reset();
}

fn return_scope(arena: &mut Arena<BufferSource<'_>>) {
    let _ = arena.try_scope(|scope| scope);
}

fn return_collection(arena: &mut Arena<BufferSource<'_>>) {
    let _ = arena.try_scope(|scope| Vec::<u8, _>::new_in(scope));
}

fn reset_during_scope(arena: &mut Arena<BufferSource<'_>>) {
    let _ = arena.try_scope(|_| arena.try_reset());
}
