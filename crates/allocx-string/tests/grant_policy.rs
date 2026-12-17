use core::mem::MaybeUninit;

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::typed::{GrantPolicy, Growth, ReservePolicy};
use allocx_testkit::GrantRecorder;

use allocx_string::String;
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
