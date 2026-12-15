use core::ptr::NonNull;

use allocx_core::AllocRequest;

use crate::ConfigError;

/// Configuration of one fixed byte region. Addresses are comparison keys,
/// never used to manufacture pointers or to establish liveness.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Window {
    start: usize,
    bytes: usize,
}

/// Validated disjoint windows in shard order.
pub struct Windows<const N: usize> {
    ranges: [Window; N],
    locator: Locator,
}

enum Locator {
    Search,
    Divide,
    Shift(u32),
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
    fn record(
        &self,
        owner: usize,
        ptr: NonNull<u8>,
        request: AllocRequest,
    ) -> Result<(), RegistrationError>;

    fn take(&self, ptr: NonNull<u8>, request: AllocRequest, shard_count: usize) -> Option<usize>;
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
    fn covers(self, addr: usize, req: AllocRequest) -> bool {
        // The exclusive upper bound was checked when binding the map.
        addr >= self.start
            && addr
                .checked_add(req.layout().size())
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
    #[inline]
    fn record(
        &self,
        owner: usize,
        ptr: NonNull<u8>,
        request: AllocRequest,
    ) -> Result<(), RegistrationError> {
        if self.ranges.get(owner).is_some_and(|w| {
            (ptr.addr().get() & (request.layout().align() - 1)) == 0
                && w.covers(ptr.addr().get(), request)
        }) {
            Ok(())
        } else {
            Err(RegistrationError::Outside)
        }
    }

    #[inline]
    fn take(&self, ptr: NonNull<u8>, request: AllocRequest, _: usize) -> Option<usize> {
        let addr = ptr.addr().get();
        if N == 1 {
            return self.ranges[0].covers(addr, request).then_some(0);
        }
        let index = self.locate(addr)?;
        self.ranges
            .get(index)?
            .covers(addr, request)
            .then_some(index)
    }
}

#[cfg(test)]
mod tests {
    use core::{alloc::Layout, ptr::NonNull};

    use allocx_core::AllocRequest;

    use super::{ConfigError, RegistrationError, Routing, Window, Windows};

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
