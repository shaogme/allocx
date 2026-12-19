use core::{alloc::Layout, mem::MaybeUninit};

use allocx::{
    arena::{Arena, TailReclaim},
    buffer::BufferSource,
    core::{AllocRequest, Trim},
    scratch::try_with_vec,
};

#[cfg(feature = "replace")]
use allocx::vec::Vec;
#[cfg(feature = "swap")]
use core::mem::swap;

fn main() {
    let mut memory = [MaybeUninit::uninit(); 128];
    let request = AllocRequest::try_new(Layout::new::<[u8; 128]>()).expect("nonzero");
    let mut arena = Arena::try_new_in(BufferSource::new(&mut memory), request, TailReclaim)
        .ok()
        .expect("arena");

    #[cfg(feature = "save-slice")]
    let mut outside = None;

    let _ = try_with_vec(&mut arena, |v| {
        #[cfg(feature = "panic-api")]
        {
            v.reserve(1);
            v.push(1_u32);
        }
        #[cfg(not(feature = "panic-api"))]
        v.try_push(1_u32).expect("element");
        #[cfg(feature = "save-slice")]
        {
            outside = Some(v.as_slice());
        }
        #[cfg(feature = "expose-allocator")]
        let _ = v.allocator();
        #[cfg(feature = "extract")]
        let _ = v.owner;
        #[cfg(feature = "replace")]
        {
            let _: &mut Vec<u32, _> = v;
        }
        #[cfg(feature = "reset")]
        let _ = arena.try_reset();
        #[cfg(feature = "trim")]
        let _ = arena.try_trim(1);
        let mut second = [MaybeUninit::uninit(); 128];
        let mut other = Arena::try_new_in(BufferSource::new(&mut second), request, TailReclaim)
            .ok()
            .expect("arena");
        let _ = try_with_vec(&mut other, |w| {
            w.try_push(2_u32).expect("element");
            #[cfg(feature = "swap")]
            swap(v, w);
            v.as_mut_slice().swap_with_slice(w.as_mut_slice());
        });
        #[cfg(feature = "view")]
        let result = v;
        #[cfg(feature = "element")]
        let result = &v.as_slice()[0];
        #[cfg(not(any(feature = "element", feature = "view")))]
        let result = v.pop();
        result
    });
    #[cfg(feature = "save-slice")]
    assert!(outside.is_some());
    arena.try_reset().expect("no borrows");
    arena.try_trim(1).expect("no borrows");
}
