use core::{
    ffi::{c_int, c_long, c_void},
    num::NonZeroUsize,
    ptr::{NonNull, null},
};

use crate::errno::Errno;

const MASK_BITS: usize = 4096;
const MASK_WORDS: usize = MASK_BITS / usize::BITS as usize;
#[cfg(target_arch = "x86_64")]
const SYS_MBIND: c_long = 237;
#[cfg(target_arch = "aarch64")]
const SYS_MBIND: c_long = 235;
#[cfg(target_arch = "x86_64")]
const SYS_MOVE_PAGES: c_long = 279;
#[cfg(target_arch = "aarch64")]
const SYS_MOVE_PAGES: c_long = 239;

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
}

/// Raw mbind mode and borrowed mask, not evidence that the policy was installed.
#[derive(Clone, Copy)]
pub enum Placement<'nodes> {
    /// Remove a range policy; use a null mask and zero maxnode.
    Default,
    /// Prefer the local node on fault; no mask.
    Local,
    /// Prefer one physical node.
    Preferred(usize),
    /// Select a set of physical nodes.
    Bind(&'nodes [usize]),
    /// Interleave across these physical nodes.
    Interleave(&'nodes [usize]),
}

/// A rejected encoding is distinct from a rejected syscall.
#[derive(Debug, Eq, PartialEq)]
pub enum InstallError {
    /// The nodes cannot be represented by the supported kernel mask.
    InvalidMask,
    /// The kernel rejected the request; carries the immediate libc errno.
    Errno(i32),
    /// A return other than the documented success or failure sentinel.
    UnexpectedResult,
}

/// A kernel-call failure is distinct from a per-page negative status.
#[derive(Debug, Eq, PartialEq)]
pub enum QueryError {
    /// The query syscall itself failed.
    Errno(i32),
    /// The syscall completed but the status for this page was negative.
    PageStatus(i32),
    /// No reliable one-page result was obtained.
    UnexpectedResult,
}

struct PlacementCall {
    mode: c_long,
    mask: [usize; MASK_WORDS + 1],
    maxnode: usize,
}

impl PlacementCall {
    fn mask_ptr(&self) -> *const usize {
        if self.maxnode == 0 {
            null()
        } else {
            self.mask.as_ptr()
        }
    }
}

impl Placement<'_> {
    fn encode(self) -> Result<PlacementCall, InstallError> {
        const MPOL_DEFAULT: c_long = 0;
        const MPOL_PREFERRED: c_long = 1;
        const MPOL_BIND: c_long = 2;
        const MPOL_INTERLEAVE: c_long = 3;
        const MPOL_LOCAL: c_long = 4;
        const MPOL_F_STATIC_NODES: c_long = 1 << 15;
        let mut mask = [0; MASK_WORDS + 1];
        let (mode, bits) = match self {
            Self::Default => (MPOL_DEFAULT, 0),
            Self::Local => (MPOL_LOCAL, 0),
            Self::Preferred(node) => {
                if node >= MASK_BITS {
                    return Err(InstallError::InvalidMask);
                }
                mask[node / usize::BITS as usize] = 1usize << (node % usize::BITS as usize);
                (MPOL_PREFERRED | MPOL_F_STATIC_NODES, node + 1)
            }
            Self::Bind(words) | Self::Interleave(words) => {
                let Some(&last) = words.last() else {
                    return Err(InstallError::InvalidMask);
                };
                if words.len() > MASK_WORDS || last == 0 {
                    return Err(InstallError::InvalidMask);
                }
                mask[..words.len()].copy_from_slice(words);
                let mode = if matches!(self, Self::Bind(_)) {
                    MPOL_BIND
                } else {
                    MPOL_INTERLEAVE
                };
                (
                    mode | MPOL_F_STATIC_NODES,
                    words.len() * usize::BITS as usize - last.leading_zeros() as usize,
                )
            }
        };
        // Linux get_nodes decrements maxnode before masking the last word.
        // Keep an additional zero word even at the highest permitted node.
        Ok(PlacementCall {
            mode,
            mask,
            maxnode: if bits == 0 { 0 } else { bits + 1 },
        })
    }

    /// Submit one mbind with flags=0. Does not migrate existing pages or probe capabilities.
    ///
    /// # Safety
    /// The caller owns the whole page-aligned range described by address and
    /// bytes, without overflow, live leases, or concurrent range transitions.
    pub unsafe fn install(
        self,
        address: NonNull<u8>,
        bytes: NonZeroUsize,
    ) -> Result<(), InstallError> {
        let call = self.encode()?;
        // SAFETY: inputs use the LP64 syscall ABI; the padded stack mask (or NULL)
        // is retained throughout the synchronous call. The caller owns the range.
        let ret = unsafe {
            syscall(
                SYS_MBIND,
                address.as_ptr().cast::<c_void>(),
                bytes.get(),
                call.mode,
                call.mask_ptr(),
                call.maxnode,
                0usize,
            )
        };
        match ret {
            0 => Ok(()),
            -1 => Err(InstallError::Errno(Errno::last())),
            _ => Err(InstallError::UnexpectedResult),
        }
    }

    /// Observe one address in the current process. No target node array is supplied:
    /// this is a query, never a request to migrate a page. No page is dereferenced.
    pub fn query(page: NonNull<u8>) -> Result<usize, QueryError> {
        let address = page.as_ptr().cast::<c_void>();
        let mut status: c_int = -1;
        // SAFETY: exactly one input pointer and one status slot live for the call.
        let ret = unsafe {
            syscall(
                SYS_MOVE_PAGES,
                0usize,
                1usize,
                &raw const address,
                null::<c_int>(),
                &raw mut status,
                0usize,
            )
        };
        observed(ret, status, Errno::last)
    }
}

fn observed(ret: c_long, status: c_int, errno: impl FnOnce() -> i32) -> Result<usize, QueryError> {
    match ret {
        -1 => Err(QueryError::Errno(errno())),
        0 if status < 0 => Err(QueryError::PageStatus(status)),
        0 => Ok(status as usize),
        _ => Err(QueryError::UnexpectedResult),
    }
}

#[test]
fn masks_retain_highest_node_and_canonical_padding() {
    for node in [0, 1, 63, 64, 127, 4095] {
        let mut requested = [0usize; MASK_WORDS];
        requested[node / 64] = 1usize << (node % 64);
        let words = &requested[..=node / 64];
        for (policy, mode) in [
            (Placement::Preferred(node), 1),
            (Placement::Bind(words), 2),
            (Placement::Interleave(words), 3),
        ] {
            let call = policy.encode().expect("valid node");
            assert_eq!(call.mode, (1 << 15) | mode);
            assert_eq!(call.maxnode, node + 2);
            assert_eq!(call.mask_ptr(), call.mask.as_ptr());
            assert_eq!(&call.mask[..words.len()], words);
            assert!(call.mask[words.len()..].iter().all(|word| *word == 0));
        }
    }
    for (policy, mode) in [(Placement::Default, 0), (Placement::Local, 4)] {
        let call = policy.encode().expect("valid");
        assert_eq!(call.mode, mode);
        assert!(call.mask_ptr().is_null());
        assert_eq!(call.maxnode, 0);
    }
    let pair = Placement::Bind(&[3]).encode().expect("two-bit mask");
    assert_eq!(pair.maxnode, 3);
    assert_eq!(pair.mask[0], 3);
    for invalid in [
        Placement::Preferred(4096),
        Placement::Bind(&[]),
        Placement::Interleave(&[1, 0]),
        Placement::Bind(&[1; MASK_WORDS + 1]),
    ] {
        assert!(matches!(invalid.encode(), Err(InstallError::InvalidMask)));
    }
}

#[test]
fn query_distinguishes_errno_page_status_node_zero_and_protocol_failure() {
    assert_eq!(observed(-1, 11, || 13), Err(QueryError::Errno(13)));
    assert_eq!(
        observed(0, -14, || panic!("no errno")),
        Err(QueryError::PageStatus(-14))
    );
    assert_eq!(observed(0, 0, || panic!("no errno")), Ok(0));
    assert_eq!(observed(0, 11, || panic!("no errno")), Ok(11));
    assert_eq!(
        observed(1, 0, || panic!("no errno")),
        Err(QueryError::UnexpectedResult)
    );
}
