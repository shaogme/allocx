use core::mem::MaybeUninit;

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::{
    AllocError, Release, ReserveError,
    typed::{GrantPolicy, Growth, ReservePolicy},
};
use allocx_testkit::{GrantFault, GrantRecorder};

use allocx_string::{String, StringEditError, StringIndexError};
use allocx_vec::Vec;

#[repr(align(4096))]
struct Storage([MaybeUninit<u8>; 4096]);

impl Storage {
    fn endpoint(&mut self) -> GrantRecorder<Buddy<BufferSource<'_>, Inline64K>> {
        let options = BuddyOptions {
            root_order: 12,
            min_order: 4,
        };
        let geometry = Geometry::try_new(options, 1).expect("valid geometry");
        GrantRecorder::new(
            Buddy::try_new_in(BufferSource::new(&mut self.0), geometry, Inline64K::new())
                .expect("one root"),
        )
    }
}

#[test]
fn utf8_and_format_preserve_the_byte_ticket() {
    let mut storage = Storage([MaybeUninit::uninit(); 4096]);
    let alloc = storage.endpoint();
    let policy = ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 11 });
    let mut bytes =
        Vec::try_with_capacity_with_policy_in(3, &alloc, policy).expect("initial issuance");
    bytes
        .try_extend_from_slice("猫".as_bytes())
        .expect("authorized slots");
    let pointer = bytes.as_ptr();
    let request = bytes.allocation_request();
    let mut text = String::try_from_utf8(bytes).ok().expect("valid text");
    assert_eq!(text.allocation_request(), request);
    assert_eq!(text.requested_bytes(), 3);
    assert_eq!(text.granted_bytes(), 11);
    text.try_write_fmt(format_args!("{}", "犬"))
        .expect("whole fragment fits");
    assert_eq!(text.as_str(), "猫犬");
    assert_eq!(text.as_ptr(), pointer);
    assert_eq!(text.spare_capacity(), 5);
    drop(text);
    let mut invalid =
        Vec::try_with_capacity_with_policy_in(3, &alloc, policy).expect("initial issuance");
    invalid.try_push(0xff).expect("one spare slot");
    let pointer = invalid.as_ptr();
    let invalid = String::try_from_utf8(invalid).err().expect("invalid text");
    let bytes = invalid.into_bytes();
    assert_eq!(bytes.as_slice(), [0xff]);
    assert_eq!(bytes.as_ptr(), pointer);
    assert_eq!(bytes.granted_bytes(), 11);
    drop(bytes);
    assert_eq!(alloc.live(), 0);
    assert_eq!(alloc.mismatches(), 0);
}

fn bounded(bytes: usize) -> ReservePolicy {
    ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: bytes })
}

#[test]
fn complete_scalars_and_index_checks_preserve_the_issuer_and_iterator_tail() {
    let mut storage = Storage([MaybeUninit::uninit(); 4096]);
    let alloc = storage.endpoint();
    let mut s = String::new_in(&alloc as &dyn Release);
    s.try_push_str_with("", bounded(0))
        .expect("valid UTF-8 operation");
    let refused = s
        .try_push_with('猫', bounded(2))
        .expect_err("operation must be refused");
    assert_eq!(
        refused.error(),
        ReserveError::GrantCeilingTooSmall {
            requested_bytes: 3,
            max_bytes: 2
        }
    );
    assert_eq!(refused.into_value(), '猫');
    assert_eq!(alloc.generation(), 0);
    s.try_push_with('a', bounded(5))
        .expect("valid UTF-8 operation");
    assert_eq!((s.requested_bytes(), s.granted_bytes()), (1, 5));
    // Existing excess belongs to this ticket, even under a zero ceiling.
    let original = s.as_ptr();
    s.try_insert_str_with(0, "é", bounded(0))
        .expect("valid UTF-8 operation");
    assert_eq!(s.as_ptr(), original);
    assert_eq!(
        s.try_insert_str_with(1, "", bounded(0)),
        Err(StringEditError::Index(StringIndexError::NotCharBoundary {
            index: 1
        }))
    );
    assert_eq!(
        s.try_insert_str_with(9, "猫", bounded(0)),
        Err(StringEditError::Index(StringIndexError::OutOfBounds {
            index: 9,
            len: 3
        }))
    );
    assert_eq!(
        s.try_insert_str_with(3, "猫", bounded(0)),
        Err(StringEditError::Reserve(
            ReserveError::GrantCeilingTooSmall {
                requested_bytes: 6,
                max_bytes: 0
            }
        ))
    );
    assert_eq!(alloc.resizes(), 0);
    let mut chars = "猫🦀!".chars();
    let refused = s
        .try_extend_with(&mut chars, bounded(6))
        .expect_err("operation must be refused");
    assert_eq!(s.as_str(), "éa猫");
    assert_eq!((s.requested_bytes(), s.granted_bytes()), (6, 6));
    assert_eq!(s.as_ptr(), original); // same class, fresh record despite identical address
    assert_eq!(alloc.generation(), 2);
    assert_eq!(
        refused.error(),
        ReserveError::GrantCeilingTooSmall {
            requested_bytes: 10,
            max_bytes: 6
        }
    );
    assert_eq!(chars.as_str(), "!");
    let ptr = s.as_ptr();
    let request = s.allocation_request();
    let ch = refused.into_value();
    alloc.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
    let refusal = s
        .try_push_with(ch, ReservePolicy::grow())
        .expect_err("operation must be refused");
    assert_eq!(
        refusal.error(),
        ReserveError::Alloc(AllocError::quota_exceeded())
    );
    assert_eq!(s.as_ptr(), ptr);
    assert_eq!(s.allocation_request(), request);
    assert_eq!(s.as_str(), "éa猫");
    assert_eq!(alloc.generation(), 2);
    s.try_push_with(refusal.into_value(), ReservePolicy::grow())
        .expect("valid UTF-8 operation");
    s.try_extend_with(&mut chars, bounded(0))
        .expect("valid UTF-8 operation");
    assert_eq!(s.as_str(), "éa猫🦀!");
    assert_eq!((s.requested_bytes(), s.granted_bytes()), (12, 16));
    s.try_push_str("123456").expect("valid UTF-8 operation");
    assert_eq!((s.requested_bytes(), s.granted_bytes()), (24, 24));
    drop(s);
    assert_eq!((alloc.live(), alloc.mismatches()), (0, 0));
}
