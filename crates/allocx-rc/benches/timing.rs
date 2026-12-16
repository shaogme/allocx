//! No tracing or fault injection in these paths. All handle round trips
//! operate on one independent control block per input, never a shared root.

use std::{
    hint::black_box,
    io::{Error, Result},
    ops::Deref,
    ptr::{eq, from_ref},
    rc::{Rc as StdRc, Weak as StdWeak},
    time::{Duration, Instant},
};

use allocx_bench::{BenchConfig, Comparison, Datum, HostSystem, Output, Stage};
use allocx_rc::{Rc, Weak};

use super::{Input, Word, digest, require};

trait Owner: Deref<Target = Word> + Sized {
    type Weak;

    fn new(word: u64) -> Self;

    fn strong(&self) -> Self;

    fn weak(&self) -> Self::Weak;

    fn copy_weak(weak: &Self::Weak) -> Self::Weak;

    fn upgrade(weak: &Self::Weak) -> Option<Self>;

    fn make_mut(&mut self) -> &mut Word;

    fn counts(&self) -> (usize, usize);
}

impl Owner for StdRc<Word> {
    type Weak = StdWeak<Word>;

    fn new(word: u64) -> Self {
        Self::new(Word::new(word))
    }

    fn strong(&self) -> Self {
        self.clone()
    }

    fn weak(&self) -> Self::Weak {
        Self::downgrade(self)
    }

    fn copy_weak(weak: &Self::Weak) -> Self::Weak {
        weak.clone()
    }

    fn upgrade(weak: &Self::Weak) -> Option<Self> {
        weak.upgrade()
    }

    fn make_mut(&mut self) -> &mut Word {
        Self::make_mut(self)
    }

    fn counts(&self) -> (usize, usize) {
        (Self::strong_count(self), Self::weak_count(self))
    }
}

#[repr(transparent)]
struct Hosted(Rc<Word, HostSystem>);

impl Deref for Hosted {
    type Target = Word;

    fn deref(&self) -> &Word {
        &self.0
    }
}

impl Owner for Hosted {
    type Weak = Weak<Word, HostSystem>;

    fn new(word: u64) -> Self {
        Self(Rc::try_new_in(Word::new(word), HostSystem).expect("unexpected Rc allocation failure"))
    }

    fn strong(&self) -> Self {
        #[cfg(feature = "panic-api")]
        return Self(self.0.clone());
        #[cfg(not(feature = "panic-api"))]
        Self(self.0.try_clone().expect("unexpected strong overflow"))
    }

    fn weak(&self) -> Self::Weak {
        #[cfg(feature = "panic-api")]
        return Rc::downgrade(&self.0);
        #[cfg(not(feature = "panic-api"))]
        self.0.try_downgrade().expect("unexpected weak overflow")
    }

    fn copy_weak(weak: &Self::Weak) -> Self::Weak {
        #[cfg(feature = "panic-api")]
        return weak.clone();
        #[cfg(not(feature = "panic-api"))]
        weak.try_clone().expect("unexpected weak overflow")
    }

    fn upgrade(weak: &Self::Weak) -> Option<Self> {
        #[cfg(feature = "panic-api")]
        return weak.upgrade().map(Self);
        #[cfg(not(feature = "panic-api"))]
        weak.try_upgrade()
            .expect("unexpected strong overflow")
            .map(Self)
    }

    fn make_mut(&mut self) -> &mut Word {
        Rc::try_make_mut(&mut self.0).expect("unexpected Rc separation failure")
    }

    fn counts(&self) -> (usize, usize) {
        (Rc::strong_count(&self.0), Rc::weak_count(&self.0))
    }
}

// Verify transient counts while acquired, not only the state after a round trip.
fn transitions<B: Owner>(word: u64) -> Result<()> {
    let first = B::new(word);
    let second = first.strong();
    require(
        first.counts() == (2, 0) && eq(&*first, &*second) && first.value() == word,
        "strong clone",
    )?;
    let weak = first.weak();
    let copy = B::copy_weak(&weak);
    require(second.counts() == (2, 2), "weak clone")?;
    drop(first);
    drop(weak);
    let upgraded = B::upgrade(&copy).ok_or_else(|| Error::other("lost live weak"))?;
    require(
        second.counts() == (2, 1) && eq(&*second, &*upgraded),
        "live upgrade",
    )?;
    drop(upgraded);
    require(second.counts() == (1, 1), "strong release")?;
    drop(second);
    require(B::upgrade(&copy).is_none(), "resurrected payload")
}

#[derive(Clone, Copy)]
pub(super) enum Op {
    New,
    DropLast,
    Strong,
    Downgrade,
    Weak,
    Live,
    Expired,
    Unique,
    Shared,
    Dissociate,
}

impl Op {
    fn describe(self) -> (&'static str, &'static str) {
        match self {
            Self::New => (
                "rc.new",
                "construct into reserved slots; drop outside clock",
            ),
            Self::DropLast => ("rc.drop-last", "drop prebuilt last owners, no weak"),
            Self::Strong => ("rc.clone-drop", "strong clone + immediate drop"),
            Self::Downgrade => ("rc.downgrade-drop", "downgrade + immediate drop"),
            Self::Weak => ("rc.weak-clone-drop", "live weak clone + immediate drop"),
            Self::Live => ("rc.upgrade-live", "upgrade live, count successes and drop"),
            Self::Expired => (
                "rc.upgrade-expired",
                "upgrade after last owner, count successes",
            ),
            Self::Unique => ("rc.make-unique", "make_mut + increment, one strong"),
            Self::Shared => ("rc.make-shared", "make_mut + increment, second strong held"),
            Self::Dissociate => ("rc.make-weak", "make_mut + increment, only a weak peer"),
        }
    }

    fn expected(self, words: &[u64]) -> u64 {
        digest(words.iter().map(|&word| match self {
            Self::Expired => 0,
            Self::Unique | Self::Shared | Self::Dissociate => word.wrapping_add(1),
            _ => word,
        }))
    }

    // Reuse a fixed set of control blocks across the complete measured batch.
    fn handles<B: Owner>(self, words: &[u64], reps: usize) -> Result<(u64, Duration)> {
        let mut owners: Vec<_> = words.iter().copied().map(B::new).collect();
        let weak: Vec<_> = if matches!(self, Self::Weak | Self::Live | Self::Expired) {
            owners.iter().map(B::weak).collect()
        } else {
            Vec::new()
        };
        if matches!(self, Self::Expired) {
            owners.clear();
        }
        let mut hits = 0_u64;
        let start = Instant::now();
        for _ in 0..reps {
            match self {
                Self::Strong => {
                    for owner in &owners {
                        drop(black_box(black_box(owner).strong()));
                    }
                }
                Self::Downgrade => {
                    for owner in &owners {
                        drop(black_box(black_box(owner).weak()));
                    }
                }
                Self::Weak => {
                    for peer in &weak {
                        drop(black_box(B::copy_weak(black_box(peer))));
                    }
                }
                Self::Live | Self::Expired => {
                    for peer in &weak {
                        let acquired = black_box(B::upgrade(black_box(peer)));
                        hits += u64::from(acquired.is_some());
                        drop(acquired);
                    }
                }
                _ => return Err(Error::other("not a handle operation")),
            }
        }
        let elapsed = start.elapsed();
        let expected_hits = if matches!(self, Self::Live) {
            words.len() as u64 * reps as u64
        } else {
            0
        };
        require(hits == expected_hits, "wrong upgrade outcome")?;
        if matches!(self, Self::Expired) {
            require(
                weak.iter().all(|peer| B::upgrade(peer).is_none()),
                "expired upgrade",
            )?;
            return Ok((digest(weak.iter().map(|_| hits)), elapsed));
        }
        let count = usize::from(!weak.is_empty());
        require(
            owners.iter().all(|owner| owner.counts() == (1, count))
                && owners
                    .iter()
                    .zip(&weak)
                    .all(|(owner, peer)| B::upgrade(peer).is_some_and(|copy| eq(&*copy, &**owner))),
            "unbalanced handle round trip",
        )?;
        Ok((digest(owners.iter().map(|v| v.value())), elapsed))
    }

    // Rebuild the exact ownership topology before each destructive pass.
    fn fresh<B: Owner>(self, words: &[u64], reps: usize) -> Result<(u64, Duration)> {
        let mut owners = Vec::<B>::with_capacity(words.len());
        let mut elapsed = Duration::ZERO;
        let mut result = None;
        for _ in 0..reps {
            owners.clear();
            if !matches!(self, Self::New) {
                owners.extend(words.iter().copied().map(B::new));
                black_box(&owners);
            }
            let mut shared = Vec::new();
            let mut weak = Vec::new();
            let mut addresses = Vec::new();
            match self {
                Self::Shared => shared.extend(owners.iter().map(B::strong)),
                Self::Dissociate => weak.extend(owners.iter().map(B::weak)),
                Self::Unique => addresses.extend(owners.iter().map(|v| from_ref(&**v))),
                Self::DropLast => result = Some(digest(owners.iter().map(|v| v.value()))),
                _ => {}
            }
            let start = Instant::now();
            match self {
                Self::New => {
                    for &word in black_box(words) {
                        owners.push(black_box(B::new(word)));
                    }
                }
                Self::DropLast => {
                    for owner in owners.drain(..) {
                        drop(black_box(owner));
                    }
                }
                Self::Unique | Self::Shared | Self::Dissociate => {
                    for owner in &mut owners {
                        let word = black_box(owner).make_mut();
                        word.increment();
                    }
                }
                _ => return Err(Error::other("not a fresh operation")),
            }
            black_box(&owners);
            elapsed += start.elapsed();
            if matches!(self, Self::DropLast) {
                require(owners.is_empty(), "incomplete last drop")?;
                continue;
            }
            require(
                owners.len() == words.len() && owners.iter().all(|v| v.counts() == (1, 0)),
                "not unique after construction or mutation",
            )?;
            require(
                owners.iter().zip(addresses).all(|(v, p)| eq(&**v, p))
                    && shared
                        .iter()
                        .zip(words)
                        .all(|(v, &w)| v.value() == w && v.counts() == (1, 0))
                    && weak.iter().all(|peer| B::upgrade(peer).is_none()),
                "incorrect separation",
            )?;
            result = Some(digest(owners.iter().map(|v| v.value())));
        }
        Ok((
            result.ok_or_else(|| Error::other("empty Rc sample"))?,
            elapsed,
        ))
    }

    fn sample<B: Owner>(self, words: &[u64], reps: usize) -> Result<(Datum, Duration)> {
        let (digest, elapsed) = match self {
            Self::New | Self::DropLast | Self::Unique | Self::Shared | Self::Dissociate => {
                self.fresh::<B>(words, reps)?
            }
            _ => self.handles::<B>(words, reps)?,
        };
        Ok((
            Datum {
                units_per_iter: words.len() as u64,
                digest,
            },
            elapsed,
        ))
    }

    pub(super) fn run(config: &BenchConfig, output: &mut Output, input: &Input) -> Result<()> {
        let stage = config.inputs().stage;
        if stage == Stage::Verify {
            transitions::<StdRc<Word>>(input.words()[0])?;
            transitions::<Hosted>(input.words()[0])?;
        }
        let handles = [Op::Strong, Op::Downgrade, Op::Weak, Op::Live, Op::Expired];
        let fallible = [
            Op::New,
            Op::DropLast,
            Op::Unique,
            Op::Shared,
            Op::Dissociate,
        ];
        for op in handles.into_iter().chain(
            fallible
                .into_iter()
                .filter(|_| !cfg!(feature = "panic-api")),
        ) {
            let (id, setup) = op.describe();
            let mut spec = input.spec(id, Stage::Timing, setup, op.expected(input.words()));
            spec.unit = match op {
                Op::Strong | Op::Downgrade | Op::Weak => "roundtrip",
                Op::Live | Op::Expired => "attempt",
                _ => "owner",
            };
            spec.comparison = Comparison::Paired("std-Rc-System");
            let reference = |n| op.sample::<StdRc<Word>>(input.words(), n);
            let candidate = |n| op.sample::<Hosted>(input.words(), n);
            match stage {
                Stage::Plan => output.plan(config, &spec)?,
                Stage::Verify => {
                    let control = reference(1)?.0;
                    require(
                        control.digest == spec.expected.digest
                            && control.units_per_iter == spec.items,
                        "std Rc mismatch",
                    )?;
                    output.check(&spec, candidate(1)?.0)?;
                }
                Stage::Timing => output.execute_timed(config, &spec, reference, candidate)?,
                _ => {}
            }
        }
        Ok(())
    }
}
