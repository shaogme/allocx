use core::{
    alloc::Layout,
    error::Error as CoreError,
    fmt::{self, Display, Formatter},
    mem::{align_of, size_of},
    ptr::null,
};

use allocx_core::AllocRequest;

const HEADER_SIGNATURE: u32 = 0xA110_CA7E;
pub(super) const HEADER_LIVE: u8 = 1;
pub(super) const HEADER_CACHED: u8 = 2;
pub(super) const HEADER_RELEASED: u8 = 3;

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
    /// The fixed per-thread retention bound overflows `usize`.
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
    owner: *const (),
    owner_inverse: usize,
    class_index: usize,
    signature: u32,
    state: u8,
}

impl ThreadCacheHeader {
    pub(super) fn new(class_index: usize, state: u8) -> Self {
        let owner = null();
        Self {
            owner,
            owner_inverse: !(owner as usize),
            class_index,
            signature: Self::signature(class_index, owner),
            state,
        }
    }

    fn signature(class_index: usize, owner: *const ()) -> u32 {
        let address = owner as usize;
        let folded_address = address ^ address.rotate_right(17) ^ address.rotate_right(37);
        HEADER_SIGNATURE ^ folded_address as u32 ^ (class_index as u32).rotate_left(11)
    }

    #[cfg(feature = "remote-free")]
    pub(super) fn owner(&self) -> *const () {
        self.owner
    }

    pub(super) fn set_owner(&mut self, owner: *const ()) {
        self.owner = owner;
        self.owner_inverse = !(owner as usize);
        self.signature = Self::signature(self.class_index, owner);
    }

    pub(super) fn set_state(&mut self, state: u8) {
        self.state = state;
    }

    #[cfg(test)]
    pub(super) fn corrupt_owner_for_test(&mut self, owner: *const ()) {
        self.owner = owner;
    }

    pub(super) fn matches_live_class(&self, class_index: usize) -> bool {
        self.class_index == class_index
            && self.owner_inverse == !(self.owner as usize)
            && self.signature == Self::signature(self.class_index, self.owner)
            && self.state == HEADER_LIVE
    }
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
