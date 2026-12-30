use allocx_sys::cpu::{Glibc as Snapshot, GlibcLeaf};
use core::array::from_fn;

use crate::{
    InitSource,
    detect::publication::{FeatureBits, Grant},
    engine::Profile,
};

const EBX: usize = 1;
const ECX: usize = 2;
const EDX: usize = 3;

pub(crate) struct Glibc;

impl Glibc {
    fn usable(leaf: GlibcLeaf) -> [u32; 4] {
        from_fn(|index| leaf.cpuid[index] & leaf.active[index])
    }

    pub(crate) unsafe fn grant() -> Option<Grant> {
        // SAFETY: Qualified host guarantees an initialized genuine glibc runtime.
        let one = Self::usable(unsafe { Snapshot::signature()? });
        if let Some(profile) = Self::narrow(one) {
            return profile
                .map(|level| Grant::extended(InitSource::GlibcSnapshot, level, one[ECX], 0));
        }
        // SAFETY: Same initialized immutable table.
        let seven = Self::usable(unsafe { Snapshot::extended()? });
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
        if one[EDX] & FeatureBits::sse2() != FeatureBits::sse2() {
            Some(None)
        } else if one[ECX] & (FeatureBits::pre_avx() | FeatureBits::save_avx())
            != FeatureBits::pre_avx() | FeatureBits::save_avx()
        {
            Some(Some(Profile::Sse2))
        } else {
            None
        }
    }

    fn wide(ecx: u32, ebx: u32) -> Profile {
        if ebx & FeatureBits::avx2() == 0 {
            Profile::Sse2
        } else if ecx & FeatureBits::avx512_base() != FeatureBits::avx512_base()
            || ebx & FeatureBits::f() == 0
        {
            Profile::Avx2
        } else if ebx & FeatureBits::bw() == 0 {
            Profile::Avx512F
        } else {
            Profile::Avx512Bw
        }
    }
}

#[test]
fn individually_active_extensions_never_fill_a_dependency_hole() {
    let one = [
        0,
        0,
        FeatureBits::pre_avx() | FeatureBits::save_avx() | FeatureBits::avx512_base(),
        FeatureBits::sse2(),
    ];
    assert_eq!(Glibc::narrow(one), None);
    let all = FeatureBits::avx2() | FeatureBits::f() | FeatureBits::bw();
    assert_eq!(Glibc::wide(one[ECX], all), Profile::Avx512Bw);
    assert_eq!(
        Glibc::wide(one[ECX], all & !FeatureBits::bw()),
        Profile::Avx512F
    );
    assert_eq!(
        Glibc::wide(one[ECX], all & !FeatureBits::f()),
        Profile::Avx2
    );
    assert_eq!(
        Glibc::wide(one[ECX], all & !FeatureBits::avx2()),
        Profile::Sse2
    );
    for index in [12, 29] {
        assert_eq!(Glibc::wide(one[ECX] & !(1 << index), all), Profile::Avx2);
    }
}

#[test]
fn independently_usable_ext_bits_require_both_presence_and_active_evidence() {
    // glibc's public feature table includes AES, but disabling an arbitrary
    // name through glibc.cpu.hwcaps is not a guaranteed loader interface.
    // Test all four evidence combinations at the actual public ABI boundary.
    use crate::{Capabilities, KernelClass, detect::publication::FeatureBits};
    for present in [false, true] {
        for active in [false, true] {
            let leaf = |base, at, bit| {
                let mut pair = GlibcLeaf {
                    cpuid: base,
                    active: base,
                };
                if present {
                    pair.cpuid[at] |= bit;
                }
                if active {
                    pair.active[at] |= bit;
                }
                Glibc::usable(pair)
            };
            let one = leaf(
                [
                    0,
                    0,
                    FeatureBits::pre_avx() | FeatureBits::save_avx() | FeatureBits::avx512_base(),
                    FeatureBits::sse2(),
                ],
                ECX,
                FeatureBits::aes(),
            );
            let seven = leaf(
                [
                    0,
                    FeatureBits::avx2() | FeatureBits::f() | FeatureBits::bw(),
                    0,
                    0,
                ],
                EBX,
                FeatureBits::dq(),
            );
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
