use core::mem::MaybeUninit;

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_testkit::GrantRecorder;

use allocx_cow::Cow;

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
fn borrowed_slice_has_no_ticket_and_materialization_retains_its_grant() {
    let mut storage = Storage([MaybeUninit::uninit(); 4096]);
    let alloc = storage.endpoint();
    let source = [1u32, 2, 3];
    let mut cow = Cow::borrowed(source.as_slice(), &alloc);
    assert!(cow.is_borrowed());
    assert_eq!(alloc.generation(), 0);
    assert_eq!(alloc.live(), 0);
    let owned = cow
        .try_to_mut()
        .unwrap_or_else(|error| panic!("materialization failed: {}", error.error()));
    assert_eq!(owned.requested_bytes(), 12);
    assert_eq!(owned.granted_bytes(), 16);
    let pointer = owned.as_ptr();
    owned.try_push(4).expect("fourth slot is authorized");
    assert!(cow.is_owned());
    assert_eq!(cow.as_ref(), [1, 2, 3, 4]);
    let owned = cow
        .try_to_mut()
        .unwrap_or_else(|error| panic!("existing owner was rejected: {}", error.error()));
    assert_eq!(owned.as_ptr(), pointer);
    assert_eq!(owned.granted_bytes(), 16);
    assert_eq!(alloc.generation(), 1);
    assert_eq!(source, [1, 2, 3]);
    drop(cow);
    assert_eq!(alloc.live(), 0);
    assert_eq!(alloc.mismatches(), 0);
}
