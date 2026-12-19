use core::array::from_fn;

use crate::{
    InitSource,
    detect::publication::{AVX2, AVX512_BASE, BW, F, Grant, PRE_AVX, SAVE_AVX, SSE2},
    engine::Profile,
};

const CPUID_INDEX_1: u32 = 0;
const CPUID_INDEX_7: u32 = 1;
const EBX: usize = 1;
const ECX: usize = 2;
const EDX: usize = 3;

// Public cpuid_feature ABI in <bits/platform/x86.h> since GLIBC_2.33.
#[repr(C)]
struct Leaf {
    cpuid: [u32; 4],
    active: [u32; 4],
}

impl Leaf {
    fn usable(&self) -> [u32; 4] {
        from_fn(|index| self.cpuid[index] & self.active[index])
    }
}

#[link(name = "c")]
unsafe extern "C" {
    fn __x86_get_cpuid_feature_leaf(index: u32) -> *const Leaf;
}

pub(crate) struct Glibc;

impl Glibc {
    unsafe fn active(index: u32) -> Option<[u32; 4]> {
        // SAFETY: The caller established an initialized genuine dynamic
        // glibc runtime. The documented function returns a pointer to
        // a persistent, initialized leaf (never retained by this crate).
        // Intersect with present bits as a secondary narrowing condition.
        let leaf = unsafe { __x86_get_cpuid_feature_leaf(index).as_ref()? };
        Some(leaf.usable())
    }

    pub(crate) unsafe fn grant() -> Option<Grant> {
        // SAFETY: Public table ABI, with the preconditions of active().
        let one = unsafe { Self::active(CPUID_INDEX_1)? };
        if let Some(profile) = Self::narrow(one) {
            return profile
                .map(|level| Grant::extended(InitSource::GlibcSnapshot, level, one[ECX], 0));
        }
        // SAFETY: Same initialized immutable table.
        let seven = unsafe { Self::active(CPUID_INDEX_7)? };
        Some(Grant::extended(
            InitSource::GlibcSnapshot,
            Self::wide(one[ECX], seven[EBX]),
            one[ECX],
            seven[EBX],
        ))
    }

    // Some(None) rejects an unrecognized baseline. None continues to
    // leaf seven; no invented value for XCR0 represents an active bit.
    fn narrow(one: [u32; 4]) -> Option<Option<Profile>> {
        if one[EDX] & SSE2 != SSE2 {
            Some(None)
        } else if one[ECX] & (PRE_AVX | SAVE_AVX) != PRE_AVX | SAVE_AVX {
            Some(Some(Profile::Sse2))
        } else {
            None
        }
    }

    fn wide(ecx: u32, ebx: u32) -> Profile {
        if ebx & AVX2 == 0 {
            Profile::Sse2
        } else if ecx & AVX512_BASE != AVX512_BASE || ebx & F == 0 {
            Profile::Avx2
        } else if ebx & BW == 0 {
            Profile::Avx512F
        } else {
            Profile::Avx512Bw
        }
    }
}

#[test]
fn individually_active_extensions_never_fill_a_dependency_hole() {
    let one = [0, 0, PRE_AVX | SAVE_AVX | AVX512_BASE, SSE2];
    assert_eq!(Glibc::narrow(one), None);
    let all = AVX2 | F | BW;
    assert_eq!(Glibc::wide(one[ECX], all), Profile::Avx512Bw);
    assert_eq!(Glibc::wide(one[ECX], all & !BW), Profile::Avx512F);
    assert_eq!(Glibc::wide(one[ECX], all & !F), Profile::Avx2);
    assert_eq!(Glibc::wide(one[ECX], all & !AVX2), Profile::Sse2);
    for index in [12, 29] {
        assert_eq!(Glibc::wide(one[ECX] & !(1 << index), all), Profile::Avx2);
    }
}

#[test]
fn independently_usable_ext_bits_require_both_presence_and_active_evidence() {
    // glibc's public feature table includes AES, but disabling an arbitrary
    // name through glibc.cpu.hwcaps is not a guaranteed loader interface.
    // Test all four evidence combinations at the actual public ABI boundary.
    use crate::{
        Capabilities, KernelClass,
        detect::publication::{AES, DQ},
    };
    for present in [false, true] {
        for active in [false, true] {
            let leaf = |base, at, bit| {
                let mut pair = Leaf {
                    cpuid: base,
                    active: base,
                };
                if present {
                    pair.cpuid[at] |= bit;
                }
                if active {
                    pair.active[at] |= bit;
                }
                pair.usable()
            };
            let one = leaf([0, 0, PRE_AVX | SAVE_AVX | AVX512_BASE, SSE2], ECX, AES);
            let seven = leaf([0, AVX2 | F | BW, 0, 0], EBX, DQ);
            let g = Grant::extended(
                InitSource::GlibcSnapshot,
                Glibc::wide(one[ECX], seven[EBX]),
                one[ECX],
                seven[EBX],
            );
            let caps = g.capabilities();
            for class in [KernelClass::AesXmm, KernelClass::Avx512FAndDq] {
                assert_eq!(
                    caps.supports(class),
                    Capabilities::for_build().supports(class) || (present && active)
                );
            }
        }
    }
}
