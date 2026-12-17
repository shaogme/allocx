use core::{alloc::Layout, mem::MaybeUninit};

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline};
use allocx_buffer::BufferSource;
use allocx_core::{AllocRequest, Allocate, Release, ResizeRange};

#[repr(align(256))]
struct Root([MaybeUninit<u8>; 256]);

fn request(size: usize, align: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(size, align).expect("valid layout"))
        .expect("non-empty request")
}

fn span(r: AllocRequest) -> usize {
    r.layout()
        .size()
        .max(r.layout().align())
        .max(16)
        .next_power_of_two()
}

#[test]
fn renewal_agrees_with_class_rounding_at_both_edges_and_alignment_steps() {
    let mut root = Root([MaybeUninit::uninit(); 256]);
    let geometry = Geometry::try_new(
        BuddyOptions {
            min_order: 4,
            root_order: 8,
        },
        1,
    )
    .expect("valid geometry");
    let buddy = Buddy::try_new_in(
        BufferSource::new(&mut root.0),
        geometry,
        Inline::<1, 4, 5>::new(),
    )
    .expect("checked geometry");
    let requests = [
        request(1, 1),
        request(15, 8),
        request(16, 16),
        request(17, 1),
        request(32, 1),
        request(33, 1),
        request(1, 32),
        request(17, 64),
        request(64, 64),
        request(65, 8),
        request(128, 1),
        request(129, 8),
        request(256, 256),
    ];
    for old in requests {
        for next in requests {
            let mut live = buddy
                .try_allocate(old.with_ceiling(256).expect("root ceiling"))
                .expect("single live block");
            let base = live.pointer();
            let keep = live.granted_len().min(next.layout().size());
            assert_eq!(live.granted_len(), span(old));
            let retained = [ResizeRange {
                source_offset: 0,
                destination_offset: 0,
                len: keep,
            }];
            // SAFETY: This last retained byte lies in the old authorization.
            // It may be beyond the request. No other byte is read below.
            unsafe { base.as_ptr().add(keep - 1).write(91) };
            // SAFETY: Same endpoint, exclusive current record, no typed values.
            let result = unsafe { buddy.try_resize(&mut live, next.exact(), &retained) };
            let same = span(old) == span(next);
            if result.is_ok() {
                assert_eq!(live.pointer() == base, same, "same class iff same address");
                assert_eq!(live.request(), next);
                assert_eq!(live.granted_len(), next.layout().size());
            } else {
                assert!(!same);
                assert_eq!(live.pointer(), base);
                assert_eq!(live.request(), old);
                assert_eq!(live.granted_len(), span(old));
            }
            // SAFETY: The requested segment survived either transition. Release
            // the current generation once, not an old pointer view.
            unsafe {
                assert_eq!(live.pointer().as_ptr().add(keep - 1).read(), 91);
                buddy.release(live);
            }
            assert_eq!(buddy.live_blocks(), 0);
        }
    }
}
