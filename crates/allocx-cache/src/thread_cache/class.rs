use core::{
    alloc::Layout,
    error::Error as CoreError,
    fmt::{self, Display, Formatter},
    mem::{align_of, size_of},
};

use allocx_core::AllocRequest;

const HEADER_SIGNATURE: u32 = 0xA110_CA7E;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub(super) enum HeaderState {
    Live = 1,
    Cached = 2,
    Released = 3,
}

/// Why a thread-cache class cannot be configured.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ThreadCacheClassError {
    /// The payload layout is zero-sized or cannot be represented as an allocation request.
    InvalidLayout,
    /// Header padding or the normalized upstream layout overflows `usize`.
    StorageLayoutOverflow,
}

/// Why a thread-cache class table cannot be initialized.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ThreadCacheTableError {
    /// Classes must be strictly ordered by size and then alignment.
    UnsortedOrDuplicate,
    /// The fixed registry-wide retention bound overflows `usize`.
    RetainedCapacityOverflow,
}

/// A payload size and alignment class for thread-local caching.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ThreadCacheClass {
    request: AllocRequest,
    prefix: usize,
    storage: AllocRequest,
}

#[repr(C)]
pub(super) struct ThreadCacheHeader {
    tag: usize,
    class_index: usize,
    signature: u32,
    state: HeaderState,
}

impl ThreadCacheHeader {
    pub(super) fn new(class_index: usize, tag: usize, state: HeaderState) -> Self {
        Self {
            tag,
            class_index,
            signature: Self::signature(class_index, tag),
            state,
        }
    }

    fn signature(class_index: usize, tag: usize) -> u32 {
        let folded = tag ^ tag.rotate_right(17) ^ tag.rotate_right(37);
        HEADER_SIGNATURE ^ folded as u32 ^ (class_index as u32).rotate_left(11)
    }

    pub(super) fn checked_tag(&self, class_index: usize, state: HeaderState) -> Option<usize> {
        (self.class_index == class_index
            && self.signature == Self::signature(class_index, self.tag)
            && self.state == state)
            .then_some(self.tag)
    }

    pub(super) fn set_state(&mut self, state: HeaderState) {
        self.state = state;
    }
}

#[cfg(test)]
#[test]
fn class_header_rejects_damaged_or_mismatched_tags() {
    let mut header = ThreadCacheHeader::new(2, 17, HeaderState::Live);
    assert_eq!(header.checked_tag(2, HeaderState::Live), Some(17));
    assert_eq!(header.checked_tag(1, HeaderState::Live), None);
    assert_eq!(header.checked_tag(2, HeaderState::Cached), None);
    header.tag ^= 1;
    assert_eq!(header.checked_tag(2, HeaderState::Live), None);
}

impl Display for ThreadCacheClassError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLayout => formatter.write_str("invalid thread-cache payload layout"),
            Self::StorageLayoutOverflow => {
                formatter.write_str("thread-cache storage layout overflow")
            }
        }
    }
}

impl CoreError for ThreadCacheClassError {}

impl Display for ThreadCacheTableError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsortedOrDuplicate => {
                formatter.write_str("thread-cache classes must be strictly ordered")
            }
            Self::RetainedCapacityOverflow => {
                formatter.write_str("thread-cache retention bound overflows usize")
            }
        }
    }
}

impl CoreError for ThreadCacheTableError {}

impl ThreadCacheClass {
    /// Creates a payload class and computes its fixed, header-prefixed upstream layout.
    pub fn try_new(layout: Layout) -> Result<Self, ThreadCacheClassError> {
        let request =
            AllocRequest::try_new(layout).map_err(|_| ThreadCacheClassError::InvalidLayout)?;
        let header_alignment = align_of::<ThreadCacheHeader>();
        let prefix = size_of::<ThreadCacheHeader>()
            .checked_add(layout.align() - 1)
            .map(|size| size & !(layout.align() - 1))
            .filter(|prefix| *prefix >= size_of::<ThreadCacheHeader>())
            .ok_or(ThreadCacheClassError::StorageLayoutOverflow)?;
        let storage_size = prefix
            .checked_add(layout.size())
            .ok_or(ThreadCacheClassError::StorageLayoutOverflow)?;
        let storage_layout =
            Layout::from_size_align(storage_size, layout.align().max(header_alignment))
                .map_err(|_| ThreadCacheClassError::StorageLayoutOverflow)?;
        let storage = AllocRequest::try_new(storage_layout)
            .map_err(|_| ThreadCacheClassError::StorageLayoutOverflow)?;
        Ok(Self {
            request,
            prefix,
            storage,
        })
    }

    /// Returns the payload size and alignment represented by this class.
    pub const fn request(self) -> AllocRequest {
        self.request
    }

    /// Returns the normalized upstream request, including the private class header.
    pub const fn storage_request(self) -> AllocRequest {
        self.storage
    }

    pub(super) const fn prefix(self) -> usize {
        self.prefix
    }
}
