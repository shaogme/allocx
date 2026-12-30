use crate::limits::{CompileError, CompileLimits, Limit, StorageStage};
use allocx_core::Release;
use allocx_vec::{ReservePolicy, Vec};
use core::mem::size_of;

pub(crate) struct Meter {
    limits: CompileLimits,
    temp: usize,
    work: usize,
}

impl Meter {
    pub(crate) const fn new(limits: CompileLimits) -> Self {
        Self {
            limits,
            temp: 0,
            work: limits.get(Limit::CompileWork),
        }
    }

    pub(crate) const fn limits(&self) -> CompileLimits {
        self.limits
    }

    pub(crate) fn tick(&mut self, amount: usize) -> Result<(), CompileError> {
        self.work = self
            .work
            .checked_sub(amount)
            .ok_or(CompileError::Limit(Limit::CompileWork))?;
        Ok(())
    }

    pub(crate) fn push<T, A: Release>(
        &mut self,
        v: &mut Vec<T, A>,
        x: T,
    ) -> Result<(), CompileError> {
        self.tick(1)?;
        if v.len() == v.usable_capacity() {
            let old = v.len();
            let element_size = size_of::<T>();
            // Reserve only complete elements; the cumulative limit is in request bytes.
            let next = old.max(2).checked_mul(2).ok_or(CompileError::Size)?;
            let issued = v.requested_bytes();
            let requested = next
                .checked_mul(element_size)
                .filter(|&bytes| bytes <= isize::MAX as usize)
                .ok_or(CompileError::Size)?;
            let extra = requested.checked_sub(issued).ok_or(CompileError::Size)?;
            let total = self.temp.checked_add(extra).ok_or(CompileError::Size)?;
            // The endpoint may allocate a replacement before releasing the old request.
            // Retired temporary vectors remain conservatively charged for this compilation.
            let peak = total.checked_add(issued).ok_or(CompileError::Size)?;
            self.limits.check(Limit::TemporaryBytes, peak)?;
            self.tick(old)?;
            v.try_reserve_with(next - old, ReservePolicy::exact())
                .map_err(|e| CompileError::Storage(StorageStage::Temporary, e))?;
            self.temp = total;
        }
        v.try_push_reserved(x).map_err(|_| CompileError::Size)
    }
}

impl Meter {
    pub(crate) fn array<T, A: Release>(count: usize, a: A) -> Result<Vec<T, A>, CompileError> {
        if count
            .checked_mul(size_of::<T>())
            .is_none_or(|bytes| bytes > isize::MAX as usize)
        {
            return Err(CompileError::Size);
        }
        Vec::try_with_capacity_with_policy_in(count, a, ReservePolicy::exact())
            .map_err(|e| CompileError::Storage(StorageStage::Program, e))
    }

    pub(crate) fn exact_copy<T: Copy, A: Release>(
        src: &[T],
        a: A,
    ) -> Result<Vec<T, A>, CompileError> {
        let mut v = Self::array(src.len(), a)?;
        for &x in src {
            v.try_push_reserved(x).map_err(|_| CompileError::Size)?;
        }
        Ok(v)
    }
}
