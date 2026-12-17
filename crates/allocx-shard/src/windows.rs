use core::ptr::NonNull;

use allocx_core::{AllocRequest, grant::GrantGoal};

use crate::ConfigError;

/// Configuration of one fixed byte region. Addresses are comparison keys,
/// never used to manufacture pointers or to establish liveness.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Window {
    start: usize,
    bytes: usize,
}

enum Locator {
    Search,
    Divide,
    Shift(u32),
}

/// Validated disjoint windows in shard order.
pub struct Windows<const N: usize> {
    ranges: [Window; N],
    locator: Locator,
}

pub enum RegistrationError {
    Outside,
    #[cfg(feature = "owner-table")]
    Full,
    #[cfg(feature = "owner-table")]
    Duplicate,
}

// Private module; only validated maps can be installed in a domain. There is
// deliberately no way to borrow a live map separately or to replace it.
pub trait Routing {
    fn grant_goal(&self, goal: GrantGoal) -> GrantGoal {
        goal
    }

    fn record(
        &self,
        owner: usize,
        ptr: NonNull<u8>,
        request: AllocRequest,
    ) -> Result<(), RegistrationError> {
        self.record_span(owner, ptr, request, 0)
    }

    fn take(&self, ptr: NonNull<u8>, request: AllocRequest, shard_count: usize) -> Option<usize> {
        self.take_span(ptr, request, 0, shard_count)
    }

    fn record_span(
        &self,
        owner: usize,
        ptr: NonNull<u8>,
        request: AllocRequest,
        granted: usize,
    ) -> Result<(), RegistrationError>;

    fn take_span(
        &self,
        ptr: NonNull<u8>,
        request: AllocRequest,
        granted: usize,
        shard_count: usize,
    ) -> Option<usize>;
}

impl Window {
    /// Describes [start, start + bytes). The constructor for the whole
    /// domain checks nonempty lengths, endpoints and ordering together.
    pub const fn new(start: usize, bytes: usize) -> Self {
        Self { start, bytes }
    }

    /// The beginning of this interval.
    pub const fn start(self) -> usize {
        self.start
    }

    /// The length of this interval in bytes.
    pub const fn bytes(self) -> usize {
        self.bytes
    }

    #[inline]
    fn covers(self, addr: usize, req: AllocRequest, granted: usize) -> bool {
        // The exclusive upper bound was checked when binding the map.
        addr.is_multiple_of(req.layout().align())
            && addr >= self.start
            && addr
                .checked_add(req.layout().size().max(granted))
                .is_some_and(|end| end <= self.start + self.bytes)
    }
}

impl<const N: usize> Windows<N> {
    pub(crate) fn validate(ranges: [Window; N]) -> Result<Self, ConfigError> {
        let first = ranges.first().ok_or(ConfigError::Empty)?;
        let mut last_end = first.start;
        let mut contiguous = true;
        for (index, range) in ranges.iter().enumerate() {
            if range.bytes == 0 {
                return Err(ConfigError::InvalidWindow(index));
            }
            if range.start < last_end {
                return Err(ConfigError::Overlap(index));
            }
            contiguous &= range.start == last_end && range.bytes == first.bytes;
            last_end = range
                .start
                .checked_add(range.bytes)
                .ok_or(ConfigError::InvalidWindow(index))?;
        }
        let locator = if !contiguous {
            Locator::Search
        } else if first.bytes.is_power_of_two() {
            Locator::Shift(first.bytes.trailing_zeros())
        } else {
            Locator::Divide
        };
        Ok(Self { ranges, locator })
    }

    pub(crate) fn window(&self, id: usize) -> Option<Window> {
        self.ranges.get(id).copied()
    }

    #[inline]
    fn locate(&self, addr: usize) -> Option<usize> {
        let first = self.ranges.first()?;
        match self.locator {
            Locator::Shift(bits) => Some(addr.checked_sub(first.start)? >> bits),
            Locator::Divide => Some(addr.checked_sub(first.start)? / first.bytes),
            Locator::Search => self
                .ranges
                .partition_point(|range| range.start <= addr)
                .checked_sub(1),
        }
    }
}

impl<const N: usize> Routing for Windows<N> {
    // The original unsafe constructor proves request coverage only.
    fn grant_goal(&self, goal: GrantGoal) -> GrantGoal {
        GrantGoal::exact(goal.request())
    }

    #[inline]
    fn record_span(
        &self,
        owner: usize,
        ptr: NonNull<u8>,
        request: AllocRequest,
        granted: usize,
    ) -> Result<(), RegistrationError> {
        if self
            .ranges
            .get(owner)
            .is_some_and(|w| w.covers(ptr.addr().get(), request, granted))
        {
            Ok(())
        } else {
            Err(RegistrationError::Outside)
        }
    }

    #[inline]
    fn take_span(
        &self,
        ptr: NonNull<u8>,
        request: AllocRequest,
        granted: usize,
        _: usize,
    ) -> Option<usize> {
        let addr = ptr.addr().get();
        if N == 1 {
            return self.ranges[0].covers(addr, request, granted).then_some(0);
        }
        let index = self.locate(addr)?;
        self.ranges
            .get(index)?
            .covers(addr, request, granted)
            .then_some(index)
    }
}

/// Full grant confinement, available only from the controlled pool factories.
#[cfg(feature = "pools")]
pub struct GrantWindows<const N: usize>(Windows<N>);

#[cfg(feature = "pools")]
impl<const N: usize> GrantWindows<N> {
    pub(crate) fn from_pools(owners: Windows<N>) -> Self {
        Self(owners)
    }

    pub(crate) fn window(&self, id: usize) -> Option<Window> {
        self.0.window(id)
    }
}

#[cfg(feature = "pools")]
impl<const N: usize> Routing for GrantWindows<N> {
    fn record_span(
        &self,
        owner: usize,
        ptr: NonNull<u8>,
        request: AllocRequest,
        granted: usize,
    ) -> Result<(), RegistrationError> {
        self.0.record_span(owner, ptr, request, granted)
    }

    fn take_span(
        &self,
        ptr: NonNull<u8>,
        request: AllocRequest,
        granted: usize,
        shard_count: usize,
    ) -> Option<usize> {
        self.0.take_span(ptr, request, granted, shard_count)
    }
}

#[cfg(test)]
mod tests {
    use core::{alloc::Layout, ptr::NonNull};

    use allocx_core::AllocRequest;

    use super::{ConfigError, RegistrationError, Routing, Window, Windows};

    #[test]
    fn windows_validate_full_authority_and_alignment_without_dereferencing() {
        let mut region = [0u8; 32];
        let base = NonNull::from(&mut region[0]);
        let owner = Windows::validate([Window::new(base.addr().get(), 17)]).expect("valid");
        let request = AllocRequest::try_new(Layout::new::<[u8; 17]>()).expect("bytes");
        assert!(owner.record_span(0, base, request, 17).is_ok());
        assert!(matches!(
            owner.record_span(0, base, request, 25),
            Err(RegistrationError::Outside)
        ));
        assert_eq!(owner.take_span(base, request, 25, 1), None);
        assert_eq!(owner.take_span(base, request, 17, 1), Some(0));
    }

    #[test]
    fn reject_bad_geometry_without_installing_endpoints() {
        for (ranges, cause) in [
            (
                [Window::new(0, 1), Window::new(1, 0)],
                ConfigError::InvalidWindow(1),
            ),
            (
                [Window::new(0, 1), Window::new(usize::MAX, 1)],
                ConfigError::InvalidWindow(1),
            ),
            (
                [Window::new(1, 2), Window::new(2, 4)],
                ConfigError::Overlap(1),
            ),
            (
                [Window::new(5, 1), Window::new(0, 2)],
                ConfigError::Overlap(1),
            ),
        ] {
            assert_eq!(Windows::validate(ranges).err(), Some(cause));
        }
    }

    #[test]
    fn independent_interval_oracle_covers_every_start_and_end_with_holes() {
        let mut bytes = [0_u8; 37];
        let base = NonNull::from(&mut bytes).cast::<u8>();
        for layout in [
            [(2, 8), (10, 8), (18, 8)],
            [(1, 7), (8, 7), (15, 7)],
            [(1, 4), (8, 14), (22, 8)],
        ] {
            let ranges = layout.map(|(offset, len)| Window::new(base.addr().get() + offset, len));
            let owner = Windows::validate(ranges).expect("checked intervals");
            for offset in 0..37 {
                // SAFETY: Every tested starting address is in the array.
                // Routing compares addresses only; no payload is accessed.
                let p = unsafe { base.add(offset) };
                for size in 1..=15 {
                    let request =
                        AllocRequest::try_new(Layout::from_size_align(size, 1).expect("layout"))
                            .expect("request");
                    let expected = layout.iter().position(|&(start, len)| {
                        (offset..offset + size).all(|i| (start..start + len).contains(&i))
                    });
                    assert_eq!(owner.take(p, request, 3), expected);
                    for i in 0..3 {
                        let registered = owner.record(i, p, request);
                        if expected == Some(i) {
                            assert!(registered.is_ok());
                        } else {
                            assert!(matches!(registered, Err(RegistrationError::Outside)));
                        }
                    }
                }
            }
        }
    }
}
