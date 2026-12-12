use core::{alloc::Layout, ptr};
use std::{
    cell::Cell,
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
};

use allocx_core::{AllocError, AllocRequest, Allocate, Release, ReserveError};
use allocx_cow::{Cow, ToOwnedIn};
use allocx_testkit::{InspectStatsExt, ModelAllocator, ModelConfig};

fn allocator(region_bytes: usize) -> ModelAllocator {
    match ModelAllocator::new(ModelConfig {
        region_bytes,
        max_alignment: 64,
        max_metadata_records: 8,
    }) {
        Ok(allocator) => allocator,
        Err(_) => panic!("the model allocator must be created"),
    }
}

fn request(size: usize, align: usize) -> AllocRequest {
    let layout = match Layout::from_size_align(size, align) {
        Ok(layout) => layout,
        Err(_) => panic!("the test layout must be valid"),
    };
    match AllocRequest::try_new(layout) {
        Ok(request) => request,
        Err(_) => panic!("the test request must be non-zero"),
    }
}

#[test]
fn str_stays_borrowed_until_mutation_and_only_owns_once() {
    let allocator = allocator(256);
    let source = "hello";
    let mut value = Cow::borrowed(source, &allocator);
    assert_eq!(value.as_ref(), source);
    assert!(value.is_borrowed());
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));

    let owned = match value.try_to_mut() {
        Ok(owned) => owned,
        Err(_) => panic!("the string copy must fit"),
    };
    assert!(owned.try_push_str(" world").is_ok());
    assert!(value.is_owned());
    assert_eq!(value.as_ref(), "hello world");
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));

    let _owned_again = match value.try_to_mut() {
        Ok(owned) => owned,
        Err(_) => panic!("an owned string must be returned directly"),
    };
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    drop(value);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn slice_conversion_clones_values_into_the_allocator() {
    let allocator = allocator(256);
    let source = [3, 5, 8];
    let mut value = Cow::borrowed(source.as_slice(), &allocator);
    assert_eq!(value.as_ref(), &source);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));

    let owned = match value.try_to_mut() {
        Ok(owned) => owned,
        Err(_) => panic!("the slice copy must fit"),
    };
    assert_eq!(owned.as_slice(), &source);
    assert!(owned.try_push(13).is_ok());
    assert_eq!(value.as_ref(), &[3, 5, 8, 13]);
    assert_eq!(source, [3, 5, 8]);
    drop(value);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn allocation_failure_keeps_the_borrowed_value_and_returns_the_allocator() {
    let allocator = allocator(16);
    let request = request(16, 1);
    let blocker = match allocator.try_allocate(request) {
        Ok(blocker) => blocker,
        Err(_) => panic!("the blocker must occupy the test region"),
    };
    let mut value = Cow::borrowed("a longer string", &allocator);
    let error = match value.try_to_mut() {
        Ok(_) => panic!("the exhausted allocator must reject the copy"),
        Err(error) => error,
    };
    assert_eq!(error.error(), ReserveError::Alloc(AllocError::exhausted()));
    let (error, returned_allocator) = error.into_parts();
    assert_eq!(error, ReserveError::Alloc(AllocError::exhausted()));
    assert!(ptr::eq(returned_allocator, &allocator));
    assert!(value.is_borrowed());
    assert_eq!(value.as_ref(), "a longer string");

    // SAFETY: The blocker is the unique live allocation for this exact request.
    unsafe { allocator.release(blocker, request) };
    drop(value);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

struct CloneProbe {
    clones: Rc<Cell<usize>>,
    drops: Rc<Cell<usize>>,
    panic_at: usize,
}

impl Clone for CloneProbe {
    fn clone(&self) -> Self {
        let next = self.clones.get() + 1;
        self.clones.set(next);
        if next == self.panic_at {
            panic!("clone probe panic");
        }
        Self {
            clones: Rc::clone(&self.clones),
            drops: Rc::clone(&self.drops),
            panic_at: self.panic_at,
        }
    }
}

impl Drop for CloneProbe {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

#[test]
fn clone_panic_drops_the_initialized_prefix_and_preserves_the_borrowed_value() {
    let allocator = allocator(256);
    let clones = Rc::new(Cell::new(0));
    let drops = Rc::new(Cell::new(0));
    let source = [
        CloneProbe {
            clones: Rc::clone(&clones),
            drops: Rc::clone(&drops),
            panic_at: 2,
        },
        CloneProbe {
            clones: Rc::clone(&clones),
            drops: Rc::clone(&drops),
            panic_at: 2,
        },
    ];
    let mut value = Cow::borrowed(source.as_slice(), &allocator);
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let _owned = value.try_to_mut();
    }));
    assert!(outcome.is_err());
    assert!(value.is_borrowed());
    assert_eq!(value.as_ref().len(), 2);
    assert_eq!(clones.get(), 2);
    assert_eq!(drops.get(), 1);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn trait_conversion_supports_both_str_and_slices() {
    let allocator = allocator(256);
    let string = match <str as ToOwnedIn<&ModelAllocator>>::try_to_owned_in("text", &allocator) {
        Ok(string) => string,
        Err(_) => panic!("the string conversion must fit"),
    };
    let slice = match <[u8] as ToOwnedIn<&ModelAllocator>>::try_to_owned_in(&[1, 2], &allocator) {
        Ok(slice) => slice,
        Err(_) => panic!("the slice conversion must fit"),
    };
    assert_eq!(string.as_str(), "text");
    assert_eq!(slice.as_slice(), &[1, 2]);
}
