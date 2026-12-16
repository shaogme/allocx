//! Hot-handle rounds are separate from life-cycle spans on distinct owners.

use std::{
    hint::black_box,
    io::{Error, Result},
    sync::Arc as StdArc,
    time::{Duration, Instant},
};

use allocx_arc::Arc;
use allocx_bench::{Datum, HostSystem, Output};

use super::{Input, ownership::Owner, require};

#[cfg(not(feature = "panic-api"))]
use std::{
    convert::Infallible,
    ptr::{eq, from_ref},
    result::Result as Fallible,
};

#[cfg(not(feature = "panic-api"))]
use allocx_core::TryClone;

#[derive(Clone, Copy)]
enum Hot {
    Strong,
    Downgrade,
    Weak,
    Live,
    Expired,
}

impl Hot {
    // Check the intermediate ownership state as well as the end of a batch.
    fn preflight<O: Owner<u64>>(self, owner: &O, weak: &O::Observer) -> Result<()> {
        match self {
            Self::Strong | Self::Live => {
                let peer = match self {
                    Self::Strong => owner.copy_owner(),
                    _ => O::acquire(weak).ok_or_else(|| Error::other("upgrade missed"))?,
                };
                require(
                    peer.counts() == (2, 1) && **owner == *peer,
                    "wrong strong count or value",
                )?;
            }
            Self::Downgrade | Self::Weak => {
                let observer = match self {
                    Self::Downgrade => owner.observe(),
                    _ => O::copy_weak(weak),
                };
                require(
                    owner.counts() == (1, 2) && O::acquire(&observer).as_deref() == Some(&**owner),
                    "wrong weak count or upgrade",
                )?;
            }
            Self::Expired => {}
        }
        require(owner.counts() == (1, 1), "reference not released")
    }

    fn sample<O: Owner<u64>>(
        self,
        value: u64,
        n: usize,
        repetitions: usize,
    ) -> Result<(Datum, Duration)> {
        let owner = O::new_owner(value);
        let weak = owner.observe();
        self.preflight(&owner, &weak)?;
        let root = if matches!(self, Self::Expired) {
            drop(owner);
            require(O::acquire(&weak).is_none(), "expired weak acquired")?;
            None
        } else {
            Some(owner)
        };
        let rounds = n
            .checked_mul(repetitions)
            .ok_or_else(|| Error::other("hot rounds overflow"))?;
        let mut misses = 0;
        let start = Instant::now();
        match self {
            Self::Strong => {
                let root = root.as_ref().expect("live");
                for _ in 0..rounds {
                    drop(black_box(root.copy_owner()));
                }
            }
            Self::Downgrade => {
                let root = root.as_ref().expect("live");
                for _ in 0..rounds {
                    drop(black_box(root.observe()));
                }
            }
            Self::Weak => {
                for _ in 0..rounds {
                    drop(black_box(O::copy_weak(&weak)));
                }
            }
            Self::Live | Self::Expired => {
                for _ in 0..rounds {
                    misses += usize::from(black_box(O::acquire(&weak)).is_none());
                }
            }
        }
        let elapsed = start.elapsed();
        let digest = if let Some(owner) = root {
            require(
                misses == 0 && owner.counts() == (1, 1),
                "lost owner or leaked handle",
            )?;
            *owner
        } else {
            require(misses == rounds, "expired upgrade succeeded")?;
            (misses / repetitions) as u64
        };
        require(O::acquire(&weak).is_none(), "post-drop upgrade")?;
        Ok((
            Datum {
                units_per_iter: n as u64,
                digest,
            },
            elapsed,
        ))
    }
}

#[cfg(not(feature = "panic-api"))]
#[derive(Clone, Copy)]
struct Word(u64);

#[cfg(not(feature = "panic-api"))]
impl TryClone for Word {
    type Error = Infallible;

    fn try_clone(&self) -> Fallible<Self, Self::Error> {
        Ok(*self)
    }
}

#[cfg(not(feature = "panic-api"))]
#[derive(Clone, Copy)]
enum Life {
    New,
    Last,
    LastWeak,
    Unique,
    Shared,
    Weak,
}

#[cfg(not(feature = "panic-api"))]
fn checksum(words: impl Iterator<Item = u64>) -> u64 {
    words.fold(1, |h, word| h.rotate_left(7) ^ word)
}

#[cfg(not(feature = "panic-api"))]
impl Life {
    fn sample<O: Owner<Word>>(
        self,
        words: &[Word],
        repetitions: usize,
    ) -> Result<(Datum, Duration)> {
        let n = words.len();
        let mut owners: Vec<O> = Vec::with_capacity(n);
        let mut peers = Vec::with_capacity(n);
        let mut weak = Vec::with_capacity(n);
        let mut original = Vec::with_capacity(n);
        let mut digest = 0;
        let mut elapsed = Duration::ZERO;
        for _ in 0..repetitions {
            owners.clear();
            peers.clear();
            weak.clear();
            original.clear();
            if !matches!(self, Self::New) {
                owners.extend(words.iter().copied().map(O::new_owner));
            }
            match self {
                Self::Shared => peers.extend(owners.iter().map(O::copy_owner)),
                Self::Unique => original.extend(owners.iter().map(|o| from_ref(&**o))),
                Self::Weak => weak.extend(owners.iter().map(O::observe)),
                Self::LastWeak => {
                    digest = checksum(owners.iter().map(|x| x.0));
                    weak.extend(owners.iter().map(O::observe));
                    owners.clear();
                    require(
                        weak.iter().all(|w| O::acquire(w).is_none()),
                        "expected expired weak",
                    )?;
                }
                Self::Last => digest = checksum(owners.iter().map(|x| x.0)),
                _ => {}
            }
            black_box((&owners, &weak));
            let start = Instant::now();
            match self {
                Self::New => {
                    for &word in black_box(words) {
                        owners.push(black_box(O::new_owner(word)));
                    }
                }
                Self::Last => owners.clear(),
                Self::LastWeak => weak.clear(),
                Self::Unique | Self::Shared | Self::Weak => {
                    for owner in &mut owners {
                        owner.edit().0 ^= 1;
                    }
                }
            }
            black_box((&owners, &weak));
            elapsed += start.elapsed();

            if matches!(self, Self::Last | Self::LastWeak) {
                require(
                    owners.is_empty() && weak.is_empty(),
                    "last release incomplete",
                )?;
                continue;
            }
            require(
                owners.len() == n && owners.iter().all(|o| o.counts() == (1, 0)),
                "owner not unique",
            )?;
            require(
                original
                    .iter()
                    .enumerate()
                    .all(|(i, &address)| eq(address, &*owners[i])),
                "unique edit moved payload",
            )?;
            let mask = u64::from(!matches!(self, Self::New));
            require(
                owners.iter().zip(words).all(|(o, w)| o.0 == (w.0 ^ mask)),
                "payload mismatch",
            )?;
            digest = checksum(owners.iter().map(|o| o.0));
            for (i, peer) in peers.iter().enumerate() {
                require(
                    !eq(&**peer, &*owners[i]) && peer.0 == words[i].0 && peer.counts() == (1, 0),
                    "shared separation",
                )?;
            }
            require(
                weak.iter().all(|w| O::acquire(w).is_none()),
                "old weak still live",
            )?;
        }
        Ok((
            Datum {
                units_per_iter: n as u64,
                digest,
            },
            elapsed,
        ))
    }
}

#[cfg(not(feature = "panic-api"))]
fn lifecycle(input: &Input<'_>, output: &mut Output) -> Result<()> {
    let words: Vec<_> = (0..input.items()).map(|i| Word(input.word(i))).collect();
    for op in [
        Life::New,
        Life::Last,
        Life::LastWeak,
        Life::Unique,
        Life::Shared,
        Life::Weak,
    ] {
        let (id, setup) = match op {
            Life::New => (
                "arc.new",
                "prepared words; store new owners in reserved slots; drop excluded",
            ),
            Life::Last => (
                "arc.drop-last",
                "release prebuilt sole strong owners without weak refs",
            ),
            Life::LastWeak => (
                "arc.drop-last-weak",
                "release sole weak observer after payload destruction",
            ),
            Life::Unique => (
                "arc.mut.unique",
                "exclusive owner; make_mut and flip low bit in place",
            ),
            Life::Shared => (
                "arc.mut.shared",
                "second owner alive; separate, copy and flip low bit",
            ),
            Life::Weak => (
                "arc.mut.weak",
                "weak observer only; move, dissociate and flip low bit",
            ),
        };
        let mask = u64::from(!matches!(op, Life::New | Life::Last | Life::LastWeak));
        let digest = checksum(words.iter().map(|word| word.0 ^ mask));
        let case = input.case(
            id,
            if matches!(op, Life::LastWeak) {
                "weak"
            } else {
                "owner"
            },
            setup,
            digest,
        );
        input.measure(
            output,
            &case,
            |r| op.sample::<StdArc<Word>>(&words, r),
            |r| op.sample::<Arc<Word, HostSystem>>(&words, r),
        )?;
    }
    Ok(())
}

pub(super) struct Single;

impl Single {
    pub(super) fn run(input: &Input<'_>, output: &mut Output) -> Result<()> {
        #[cfg(not(feature = "panic-api"))]
        lifecycle(input, output)?;
        let word = input.word(0);
        let n = input.items();
        for op in [
            Hot::Strong,
            Hot::Downgrade,
            Hot::Weak,
            Hot::Live,
            Hot::Expired,
        ] {
            let (id, setup) = match op {
                Hot::Strong => (
                    "arc.strong-clone",
                    "clone one hot strong and drop the non-final clone",
                ),
                Hot::Downgrade => (
                    "arc.downgrade",
                    "downgrade and drop one weak; original pair retained",
                ),
                Hot::Weak => (
                    "arc.weak-clone",
                    "clone one hot weak and drop the non-final clone",
                ),
                Hot::Live => (
                    "arc.upgrade.live",
                    "upgrade a live weak; consume status and drop result",
                ),
                Hot::Expired => (
                    "arc.upgrade.expired",
                    "upgrade an expired weak; consume status; no owner",
                ),
            };
            let expired = matches!(op, Hot::Expired);
            let case = input.case(
                id,
                if expired { "attempt" } else { "acquire-drop" },
                setup,
                if expired { n as u64 } else { word },
            );
            input.measure(
                output,
                &case,
                |r| op.sample::<StdArc<u64>>(word, n, r),
                |r| op.sample::<Arc<u64, HostSystem>>(word, n, r),
            )?;
        }
        Ok(())
    }
}
