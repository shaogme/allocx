use std::{
    hint::black_box,
    io::{Error, Result},
    time::Duration,
};

use super::{Job, Load, State};
use allocx_bench::{Datum, Output, Stage};
use allocx_sync::MutexGuard;

#[cfg(not(feature = "inspect-ext"))]
use allocx_sync::{FairMutex, Mutex};

#[cfg(feature = "inspect-ext")]
use super::profile::Events;
#[cfg(feature = "inspect-ext")]
use allocx_sync::{LockView, ProfiledFairMutex as FairMutex, ProfiledMutex as Mutex};

trait Guarded: Sync {
    fn empty() -> Self;

    fn enter(&self) -> MutexGuard<'_, State>;

    fn attempt(&self) -> Option<MutexGuard<'_, State>>;

    fn finish(self) -> State;

    #[cfg(feature = "inspect-ext")]
    fn events(&self) -> LockView<'_>;
}

impl Guarded for Mutex<State> {
    fn empty() -> Self {
        Self::new(State::default())
    }

    fn enter(&self) -> MutexGuard<'_, State> {
        self.lock()
    }

    fn attempt(&self) -> Option<MutexGuard<'_, State>> {
        self.try_lock()
    }

    fn finish(self) -> State {
        self.into_inner()
    }

    #[cfg(feature = "inspect-ext")]
    fn events(&self) -> LockView<'_> {
        self.view()
    }
}

impl Guarded for FairMutex<State> {
    fn empty() -> Self {
        Self::new(State::default())
    }

    fn enter(&self) -> MutexGuard<'_, State> {
        self.lock()
    }

    fn attempt(&self) -> Option<MutexGuard<'_, State>> {
        self.try_lock()
    }

    fn finish(self) -> State {
        self.into_inner()
    }

    #[cfg(feature = "inspect-ext")]
    fn events(&self) -> LockView<'_> {
        self.view()
    }
}

fn check_unlock(job: &Job<'_>, lock: &impl Guarded) -> Result<()> {
    if job.stage == Stage::Verify && lock.attempt().is_none() {
        return Err(Error::other("wrapper still locked after guard drop"));
    }
    Ok(())
}

// One separate, padded payload per worker in the always-successful try path.
#[repr(align(128))]
struct Private<L>(L);

fn free<L: Guarded>(
    job: &Job<'_>,
    iterations: usize,
    _out: Option<&mut Output>,
) -> Result<(Datum, Duration)> {
    let locks: Vec<_> = job.cpus.iter().map(|_| Private(L::empty())).collect();
    let (mut state, elapsed) = job.parallel(iterations, |worker, tag, count| {
        let lock = &locks[worker].0;
        for _ in 0..count {
            let mut guard = lock
                .attempt()
                .ok_or_else(|| Error::other("free try failed"))?;
            guard.done += 1;
            guard.sum += u64::from(tag);
        }
        Ok(State::default())
    })?;
    #[cfg(feature = "inspect-ext")]
    let mut out = _out;
    for (index, Private(lock)) in locks.into_iter().enumerate() {
        #[cfg(feature = "inspect-ext")]
        Events::capture(job, &lock.events(), index, out.as_deref_mut())?;
        check_unlock(job, &lock)?;
        let local = lock.finish();
        if local.done != job.work.items * iterations as u64
            || local.sum != u64::from(Job::token(job.work.seed, index)) * local.done
        {
            return Err(Error::other("private guard update mismatch"));
        }
        state.combine(local);
    }
    Ok((job.check(iterations, state)?, elapsed))
}

fn shared<L: Guarded>(
    job: &Job<'_>,
    iterations: usize,
    _out: Option<&mut Output>,
) -> Result<(Datum, Duration)> {
    let lock = L::empty();
    let hold = (job.load == Load::Held).then(|| lock.enter());
    let (mut state, elapsed) = job.parallel(iterations, |_, tag, count| {
        let mut misses = State::default();
        let step = u64::from(tag);
        match job.load {
            Load::Held => {
                for _ in 0..count {
                    if lock.attempt().is_some() {
                        return Err(Error::other("acquired while coordinator holds guard"));
                    }
                    misses.done += 1;
                    misses.sum += step;
                }
            }
            Load::Short => {
                for _ in 0..count {
                    let mut guard = lock.enter();
                    guard.done += 1;
                    guard.sum += step;
                }
            }
            Load::Long => {
                for _ in 0..count {
                    let mut guard = lock.enter();
                    guard.done += 1;
                    for _ in 0..64 {
                        guard.sum = black_box(guard.sum + step);
                    }
                }
            }
            _ => return Err(Error::other("invalid shared guard load")),
        }
        Ok(misses)
    })?;
    drop(hold);
    #[cfg(feature = "inspect-ext")]
    Events::capture(job, &lock.events(), 0, _out)?;
    check_unlock(job, &lock)?;
    let payload = lock.finish();
    if job.load == Load::Held && (payload.done != 0 || payload.sum != 0) {
        return Err(Error::other("held try changed protected state"));
    }
    state.combine(payload);
    Ok((job.check(iterations, state)?, elapsed))
}

pub(super) struct Guards;

impl Guards {
    pub(super) fn run(
        job: &Job<'_>,
        iterations: usize,
        out: Option<&mut Output>,
    ) -> Result<(Datum, Duration)> {
        match (job.backend, job.load) {
            ("mutex", Load::Free) => free::<Mutex<State>>(job, iterations, out),
            ("fair", Load::Free) => free::<FairMutex<State>>(job, iterations, out),
            ("mutex", _) => shared::<Mutex<State>>(job, iterations, out),
            ("fair", _) => shared::<FairMutex<State>>(job, iterations, out),
            _ => Err(Error::other("invalid guard wrapper")),
        }
    }
}
