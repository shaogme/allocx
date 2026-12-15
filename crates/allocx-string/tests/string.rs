use core::{alloc::Layout, iter::from_fn, mem::MaybeUninit};

use allocx_arena::{Arena, Bump};
use allocx_buffer::BufferSource;
use allocx_core::{AllocError, AllocRequest, Allocate, Release, ReserveError};
use allocx_string::{String, StringEditError, StringIndexError};
use allocx_vec::Vec;

#[cfg(feature = "serde")]
use allocx_string::StringDeserializeSeed;

#[cfg(feature = "serde")]
use serde::de::{
    DeserializeSeed,
    value::{Error as ValueError, StrDeserializer},
};

#[cfg(feature = "serde")]
use serde_test::{Token, assert_ser_tokens};

fn request(size: usize) -> AllocRequest {
    let layout = match Layout::from_size_align(size, 1) {
        Ok(layout) => layout,
        Err(_) => panic!("test layout must be valid"),
    };
    match AllocRequest::try_new(layout) {
        Ok(request) => request,
        Err(_) => panic!("test request must be non-zero"),
    }
}

fn arena(storage: &mut [MaybeUninit<u8>]) -> Arena<BufferSource<'_>> {
    let capacity = storage.len();
    match Arena::try_new_in(BufferSource::new(storage), request(capacity), Bump) {
        Ok(arena) => arena,
        Err(_) => panic!("test buffer must create an arena"),
    }
}

#[test]
fn unicode_boundaries_and_edits_preserve_utf8() {
    let mut storage = [const { MaybeUninit::uninit() }; 512];
    let arena = arena(&mut storage);
    let mut value = String::new_in(&arena);
    assert!(value.try_push_str("A🦀é").is_ok());
    assert_eq!(value.as_str(), "A🦀é");
    assert_eq!(value.try_insert_str(1, "λ🙂"), Ok(()));
    assert_eq!(value.as_str(), "Aλ🙂🦀é");
    assert_eq!(
        value.try_insert_str(4, "x"),
        Err(StringEditError::Index(StringIndexError::NotCharBoundary {
            index: 4
        }))
    );
    assert_eq!(
        value.remove(2),
        Err(StringIndexError::NotCharBoundary { index: 2 })
    );
    assert_eq!(value.remove(1), Ok('λ'));
    assert_eq!(value.remove(1), Ok('🙂'));
    assert_eq!(value.remove(1), Ok('🦀'));
    assert_eq!(value.pop(), Some('é'));
    assert_eq!(value.as_str(), "A");
    assert_eq!(value.truncate(1), Ok(()));
    assert_eq!(value.as_str(), "A");
    assert_eq!(
        value.truncate(2),
        Err(StringIndexError::OutOfBounds { index: 2, len: 1 })
    );
}

#[test]
fn invalid_utf8_returns_the_original_vec_and_validation_position() {
    let mut storage = [const { MaybeUninit::uninit() }; 256];
    let arena = arena(&mut storage);
    let mut bytes = Vec::new_in(&arena);
    for byte in [0xF0, 0x28, 0x8C, 0x28] {
        assert!(bytes.try_push(byte).is_ok());
    }
    let error = match String::try_from_utf8(bytes) {
        Ok(_) => panic!("invalid UTF-8 must be rejected"),
        Err(error) => error,
    };
    assert_eq!(error.valid_up_to(), 0);
    assert_eq!(error.error_len(), Some(1));
    assert_eq!(error.into_bytes().as_slice(), &[0xF0, 0x28, 0x8C, 0x28]);
}

#[test]
fn reserve_failure_preserves_contents() {
    let mut storage = [const { MaybeUninit::uninit() }; 64];
    let arena = arena(&mut storage);
    let mut value = match String::try_with_capacity_in(2, &arena) {
        Ok(value) => value,
        Err(_) => panic!("initial capacity must fit"),
    };
    assert!(value.try_push_str("ok").is_ok());
    let blocker = match arena.try_allocate(request(48)) {
        Ok(blocker) => blocker,
        Err(_) => panic!("remaining arena space must fit the blocker"),
    };
    assert_eq!(
        value.try_push_str("01234567890123456789012345678901234567890123456789012345678901234567"),
        Err(ReserveError::Alloc(AllocError::exhausted()))
    );
    assert_eq!(
        value.try_insert_str(
            1,
            "01234567890123456789012345678901234567890123456789012345678901234567"
        ),
        Err(StringEditError::Reserve(ReserveError::Alloc(
            AllocError::exhausted()
        )))
    );
    assert_eq!(value.as_str(), "ok");
    // SAFETY: The blocker is the unique allocation returned for this exact request.
    unsafe { arena.release(blocker, request(48)) };
}

#[test]
fn string_construction_extension_clone_and_mutable_deref_work() {
    let mut storage = [const { MaybeUninit::uninit() }; 512];
    let arena = arena(&mut storage);
    let mut value = match String::try_from_str_in("hello", &arena) {
        Ok(value) => value,
        Err(_) => panic!("the string must fit"),
    };
    value.make_ascii_uppercase();
    let mut suffix = ['!', '?'].into_iter();
    assert!(value.try_extend(&mut suffix).is_ok());
    assert_eq!(value.as_str(), "HELLO!?");

    let clone = match value.try_clone() {
        Ok(clone) => clone,
        Err(_) => panic!("the same-domain clone must fit"),
    };
    assert_eq!(clone.as_str(), value.as_str());

    let constructed = match String::try_from_iter_in("🦀".chars(), &arena) {
        Ok(value) => value,
        Err(_) => panic!("the characters must fit"),
    };
    assert_eq!(constructed.as_str(), "🦀");
}

#[test]
fn character_iterator_construction_recovers_the_failed_character_and_remainder() {
    let mut initial_storage = [const { MaybeUninit::uninit() }; 2];
    let mut initial_arena = arena(&mut initial_storage);
    let initial_error = match String::try_from_iter_in("hey".chars(), &initial_arena) {
        Ok(_) => panic!("the initial reserve must not fit"),
        Err(error) => error,
    };
    let mut initial_parts = initial_error.into_parts();
    assert!(initial_parts.partial.is_empty());
    assert_eq!(initial_parts.failed, None);
    assert_eq!(initial_parts.remaining.next(), Some('h'));
    assert_eq!(initial_parts.remaining.next(), Some('e'));
    assert_eq!(initial_parts.remaining.next(), Some('y'));
    drop(initial_parts);
    assert_eq!(initial_arena.try_reset(), Ok(()));

    let mut storage = [const { MaybeUninit::uninit() }; 6];
    let mut arena = arena(&mut storage);
    let mut next = b'a';
    let input = from_fn(|| {
        if next > b'f' {
            None
        } else {
            let character = next as char;
            next += 1;
            Some(character)
        }
    });
    let error = match String::try_from_iter_in(input, &arena) {
        Ok(_) => panic!("growth beyond the arena must fail"),
        Err(error) => error,
    };
    let mut parts = error.into_parts();
    assert_eq!(parts.partial.as_str(), "abcd");
    assert_eq!(parts.failed, Some('e'));
    assert_eq!(parts.remaining.next(), Some('f'));
    assert_eq!(parts.remaining.next(), None);
    drop(parts);
    assert_eq!(arena.try_reset(), Ok(()));
}

#[test]
fn string_extension_returns_the_failed_character_and_keeps_the_iterator_remainder() {
    let mut storage = [const { MaybeUninit::uninit() }; 6];
    let mut arena = arena(&mut storage);
    let mut value = String::new_in(&arena);
    assert!(value.try_push_str("abcd").is_ok());
    let mut input = ['e', 'f'].into_iter();
    let error = match value.try_extend(&mut input) {
        Ok(()) => panic!("growth beyond the arena must fail"),
        Err(error) => error,
    };
    assert_eq!(error.into_character(), 'e');
    assert_eq!(input.next(), Some('f'));
    assert_eq!(value.as_str(), "abcd");
    drop(value);
    assert_eq!(arena.try_reset(), Ok(()));
}

#[cfg(feature = "serde")]
#[test]
fn serde_string_serialization_and_allocator_seed_work() {
    let mut storage = [const { MaybeUninit::uninit() }; 512];
    let arena = arena(&mut storage);
    let value = match String::try_from_str_in("allocx 🦀", &arena) {
        Ok(value) => value,
        Err(_) => panic!("the string must fit"),
    };
    let tokens = [Token::Str("allocx 🦀")];
    assert_ser_tokens(&value, &tokens);

    let deserializer = StrDeserializer::<ValueError>::new("allocx 🦀");
    let restored = match StringDeserializeSeed::new(&arena).deserialize(deserializer) {
        Ok(value) => value,
        Err(_) => panic!("the string seed must deserialize"),
    };
    assert_eq!(restored.as_str(), "allocx 🦀");
}

#[cfg(feature = "serde")]
#[test]
fn serde_string_seed_maps_allocation_failure_without_leaking_a_block() {
    let mut storage = [const { MaybeUninit::uninit() }; 3];
    let mut arena = arena(&mut storage);
    let deserializer = StrDeserializer::<ValueError>::new("full");
    let result = StringDeserializeSeed::new(&arena).deserialize(deserializer);
    assert!(result.is_err());
    drop(result);
    assert_eq!(arena.try_reset(), Ok(()));
}

#[cfg(feature = "panic-api")]
#[test]
fn extending_with_chars_never_partially_writes_a_codepoint_on_failure() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let mut storage = [const { MaybeUninit::uninit() }; 4];
    let allocator = arena(&mut storage);
    let mut text = String::try_with_capacity_in(4, &allocator).expect("initial storage");
    let mut input = ['é', 'a', '界', 'b'].into_iter();
    assert!(catch_unwind(AssertUnwindSafe(|| text.extend(&mut input))).is_err());
    assert_eq!(text.as_str(), "éa");
    assert_eq!(input.next(), Some('b'));
}
