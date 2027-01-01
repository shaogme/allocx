//! Page-table geometry. All offsets are relative to the caller's unshifted base.
use core::{
    alloc::Layout,
    error::Error,
    fmt::{self, Display, Formatter},
    mem::{MaybeUninit, size_of},
};

const WIDTH: usize = u64::BITS as usize;
const WORD: usize = size_of::<u64>();
const FIELD: usize = size_of::<u32>();

/// Logical state of a page. This byte representation is used only in Flat mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum PageState {
    /// Inactive, possibly discarded. Access must first be established.
    ReservedFree,
    /// Known writable, not leased; may be reclaimed.
    CommittedFree,
    /// Part of a published extent.
    Leased,
    /// The outcome of a backend operation is unresolved. Not rentable or purgeable.
    Quarantined,
}

/// Explicit space and search trade-off for one reservation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VmMode {
    /// One byte per page; skips past the first obstacle on a failed candidate.
    Flat,
    /// Two bit planes with nonempty-word summaries for free and purgeable pages.
    Bitmap,
    /// Bit planes, a purgeable-page summary and a fixed free-run tree.
    Runs,
}

/// Exclusive metadata loan, including any spare tail. Flat takes typed pages;
/// Bitmap and Runs take a byte buffer aligned as specified by [`PageLayout`].
#[derive(Debug)]
pub enum VmMetadata<'m> {
    /// Entries for at least the rounded reservation.
    Flat(&'m mut [PageState]),
    /// Uninitialized storage, without hidden leading padding.
    Indexed(&'m mut [MaybeUninit<u8>]),
}

/// Why the requested page-table representation cannot be bound.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum PageLayoutError {
    /// Empty reservation, invalid page size or unrepresentable dimensions.
    InvalidGeometry,
    /// Only Runs permits up to two distinct power-of-two alignments larger than a page.
    InvalidAlignments,
    /// Typed pages and byte storage are not interchangeable.
    WrongStorage,
    /// The supplied metadata base does not satisfy the layout alignment.
    Misaligned,
    /// The supplied backing or snapshot buffer is too short.
    TooSmall {
        /// Minimum size in bytes.
        required: usize,
        /// Supplied size in bytes.
        supplied: usize,
    },
}

/// Byte offsets within the indexed metadata prefix. Each summary is arranged
/// from its lowest level toward the root. A one-word plane needs no summary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PageOffsets {
    /// Free-bit plane, one bit per R or C page.
    pub free: usize,
    /// Second plane, one bit per C or quarantined page.
    pub dirty: usize,
    /// Nonempty words of the intersection of the two planes.
    pub committed_summary: Option<usize>,
    /// Nonempty free words, in Bitmap only.
    pub free_summary: Option<usize>,
    /// First Runs column: prefix, then suffix, best, then the alignment columns.
    pub tree: Option<usize>,
    /// Distance between Runs columns; zero for Bitmap.
    pub column_stride: usize,
}

/// Prevalidated geometry; does not reserve virtual address space or bind memory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PageLayout {
    pages: usize,
    alignments: [usize; 2],
    summary: usize,
    layout: Layout,
    mode: VmMode,
}

impl Display for PageLayoutError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidGeometry => f.write_str("invalid VM metadata geometry"),
            Self::InvalidAlignments => f.write_str("invalid VM alignment columns"),
            Self::WrongStorage => f.write_str("VM metadata representation does not match mode"),
            Self::Misaligned => f.write_str("misaligned VM metadata storage"),
            Self::TooSmall { required, supplied } => {
                write!(f, "VM metadata requires {required} bytes, got {supplied}")
            }
        }
    }
}

impl Error for PageLayoutError {}

impl PageLayout {
    pub(crate) const fn word_width() -> usize {
        WIDTH
    }

    /// Computes a layout for exactly `pages` pages of `page_size` bytes.
    /// Optional alignment columns are in **bytes**. Runs uses 32-bit page
    /// lengths and therefore accepts at most `u32::MAX` pages.
    pub fn try_new(
        pages: usize,
        page_size: usize,
        mode: VmMode,
        alignments: &[usize],
    ) -> Result<Self, PageLayoutError> {
        let bad = PageLayoutError::InvalidGeometry;
        if pages == 0
            || !page_size.is_power_of_two()
            || pages > isize::MAX as usize / page_size
            || (mode == VmMode::Runs && pages > u32::MAX as usize)
        {
            return Err(bad);
        }
        if alignments.len() > 2 || (mode != VmMode::Runs && !alignments.is_empty()) {
            return Err(PageLayoutError::InvalidAlignments);
        }
        let mut columns = [0; 2];
        for (i, &alignment) in alignments.iter().enumerate() {
            if alignment <= page_size
                || !alignment.is_power_of_two()
                || columns.contains(&(alignment / page_size))
            {
                return Err(PageLayoutError::InvalidAlignments);
            }
            columns[i] = alignment / page_size;
        }
        let mut summary = 0usize;
        let layout = if mode == VmMode::Flat {
            Layout::array::<PageState>(pages).map_err(|_| bad)?
        } else {
            let words = pages.div_ceil(WIDTH);
            let mut width = words;
            while width > 1 {
                width = width.div_ceil(WIDTH);
                summary = summary.checked_add(width).ok_or(bad)?;
            }
            let count = words
                .checked_mul(2)
                .and_then(|n| n.checked_add(summary))
                .ok_or(bad)?;
            if mode == VmMode::Bitmap {
                Layout::array::<u64>(count.checked_add(summary).ok_or(bad)?).map_err(|_| bad)?
            } else {
                let tree = words
                    .checked_next_power_of_two()
                    .and_then(|n| n.checked_mul(2))
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|n| n.checked_mul(3 + alignments.len()))
                    .ok_or(bad)?;
                let bitmap = Layout::array::<u64>(count).map_err(|_| bad)?;
                let columns = Layout::array::<u32>(tree).map_err(|_| bad)?;
                bitmap.extend(columns).map_err(|_| bad)?.0.pad_to_align()
            }
        };
        Ok(Self {
            pages,
            alignments: columns,
            summary,
            layout,
            mode,
        })
    }

    /// Exact prefix size and mandatory base alignment.
    pub const fn layout(&self) -> Layout {
        self.layout
    }

    /// The requested representation. It is never downgraded implicitly.
    pub const fn mode(&self) -> VmMode {
        self.mode
    }

    /// Number of logical states, excluding padding.
    pub const fn page_count(&self) -> usize {
        self.pages
    }

    /// Extra Runs alignment columns in caller order, converted to page counts.
    pub fn alignment_pages(&self) -> &[usize] {
        match self.alignments {
            [0, _] => &[],
            [_, 0] => &self.alignments[..1],
            _ => &self.alignments,
        }
    }

    /// Positions for auditing the byte cost of each indexed region.
    pub fn offsets(&self) -> Option<PageOffsets> {
        if self.mode == VmMode::Flat {
            return None;
        }
        let words = self.words();
        let tree = self.mode == VmMode::Runs;
        Some(PageOffsets {
            free: 0,
            dirty: WORD * words,
            committed_summary: (self.summary != 0).then_some(2 * WORD * words),
            free_summary: (!tree && self.summary != 0).then_some(WORD * (2 * words + self.summary)),
            tree: tree.then_some(WORD * (2 * words + self.summary)),
            column_stride: if tree { self.nodes() * FIELD } else { 0 },
        })
    }

    /// Checks a loan without touching its contents or reserving address space.
    pub fn validate(&self, input: &VmMetadata<'_>) -> Result<(), PageLayoutError> {
        let (supplied, aligned) = match (self.mode, input) {
            (VmMode::Flat, VmMetadata::Flat(pages)) => (pages.len(), true),
            (VmMode::Bitmap | VmMode::Runs, VmMetadata::Indexed(bytes)) => (
                bytes.len(),
                bytes.as_ptr().addr().is_multiple_of(self.layout.align()),
            ),
            _ => return Err(PageLayoutError::WrongStorage),
        };
        let required = self.layout.size();
        if supplied < required {
            return Err(PageLayoutError::TooSmall { required, supplied });
        }
        if !aligned {
            return Err(PageLayoutError::Misaligned);
        }
        Ok(())
    }

    pub(crate) const fn words(&self) -> usize {
        self.pages.div_ceil(WIDTH)
    }

    pub(crate) const fn summary_words(&self) -> usize {
        self.summary
    }

    pub(crate) const fn bitmap_words(&self) -> usize {
        2 * self.words()
            + self.summary
                * if matches!(self.mode, VmMode::Bitmap) {
                    2
                } else {
                    1
                }
    }

    pub(crate) const fn nodes(&self) -> usize {
        if matches!(self.mode, VmMode::Runs) {
            2 * self.words().next_power_of_two() - 1
        } else {
            0
        }
    }

    pub(crate) fn fields(&self) -> usize {
        self.nodes() * (3 + self.alignment_pages().len())
    }
}
