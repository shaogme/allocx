use core::alloc::Layout;

use allocx_core::{AllocRequest, ReserveError};

use crate::backend::{Backend, Geometry};

pub(crate) struct Plan {
    geometry: Geometry,
    values: usize,
    metadata: usize,
    request: AllocRequest,
}

// A scratch entry is a *destination slot*, not a vacancy token, an
// element count, or a Chained edge. Every bit pattern is usable.
pub(crate) enum IndexPlan {
    U16(AllocRequest),
    #[cfg(target_pointer_width = "64")]
    U32(AllocRequest),
    Word(AllocRequest),
}

pub(crate) struct RebuildPlan {
    pub(crate) index: Option<IndexPlan>,
    pub(crate) transient: usize,
    pub(crate) control: usize,
    pub(crate) metadata: usize,
}

// Private to this crate. Only lossless integer widening is allowed in
// the commit loop; no fallible conversion or user code can run there.
pub(crate) trait Slot: Copy + TryFrom<usize> {
    fn widen(self) -> usize;
}

impl Slot for u16 {
    fn widen(self) -> usize {
        usize::from(self)
    }
}

#[cfg(target_pointer_width = "64")]
impl Slot for u32 {
    fn widen(self) -> usize {
        self as usize
    }
}

impl Slot for usize {
    fn widen(self) -> usize {
        self
    }
}

impl IndexPlan {
    pub(crate) fn new(len: usize, slots: usize) -> Result<Option<Self>, ReserveError> {
        if len == 0 {
            return Ok(None);
        }
        let last = slots.checked_sub(1).ok_or(ReserveError::CapacityOverflow)?;
        if usize::BITS > u16::BITS && u16::try_from(last).is_ok() {
            return Ok(Some(Self::U16(Self::array::<u16>(len)?)));
        }
        #[cfg(target_pointer_width = "64")]
        if u32::try_from(last).is_ok() {
            return Ok(Some(Self::U32(Self::array::<u32>(len)?)));
        }
        Ok(Some(Self::Word(Self::array::<usize>(len)?)))
    }

    fn array<I: Slot>(len: usize) -> Result<AllocRequest, ReserveError> {
        let layout = Layout::array::<I>(len).map_err(|_| ReserveError::CapacityOverflow)?;
        AllocRequest::try_new(layout).map_err(|_| ReserveError::CapacityOverflow)
    }

    pub(crate) fn request(&self) -> AllocRequest {
        match *self {
            Self::U16(request) | Self::Word(request) => request,
            #[cfg(target_pointer_width = "64")]
            Self::U32(request) => request,
        }
    }
}

impl Plan {
    pub(crate) fn geometry(&self) -> Geometry {
        self.geometry
    }

    pub(crate) fn request(&self) -> AllocRequest {
        self.request
    }

    pub(crate) fn values(&self) -> usize {
        self.values
    }

    pub(crate) fn metadata(&self) -> usize {
        self.metadata
    }

    pub(crate) fn rebuild(&self, len: usize, has_old: bool) -> Result<RebuildPlan, ReserveError> {
        let index = IndexPlan::new(len, self.geometry().slots())?;
        let scratch = index.as_ref().map_or(0, |i| i.request().layout().size());
        // S covers the *additional* blocks while the old allocation exists,
        // even if it contains no entries. M covers control bytes and scratch.
        let transient = if has_old {
            self.request()
                .layout()
                .size()
                .checked_add(scratch)
                .ok_or(ReserveError::CapacityOverflow)?
        } else {
            0
        };
        let control = self.geometry().meta_len()?;
        let metadata = control
            .checked_add(scratch)
            .ok_or(ReserveError::CapacityOverflow)?;
        Ok(RebuildPlan {
            index,
            transient,
            control,
            metadata,
        })
    }

    pub(crate) fn growth<K, V, B: Backend<K>>(
        current: Geometry,
        len: usize,
        debris: usize,
    ) -> Result<Self, ReserveError> {
        let need = len.checked_add(1).ok_or(ReserveError::CapacityOverflow)?;
        let slots = current.slots();
        let preferred = if B::SLACK != 0 {
            let capacity = current.limit::<K, B>(debris);
            capacity
                .checked_add(capacity.div_ceil(2))
                .map(|v| v.max(need))
        } else if need <= slots / 4 * 3 {
            Some(slots / 8 * 7)
        } else {
            (slots / 8 * 7).checked_add(1)
        };
        preferred
            .and_then(|n| Self::new::<K, V, B>(n).ok())
            .map_or_else(|| Self::new::<K, V, B>(need), Ok)
    }

    pub(crate) fn new<K, V, B: Backend<K>>(n: usize) -> Result<Self, ReserveError> {
        let overflow = ReserveError::CapacityOverflow;
        let geometry = Geometry::for_capacity::<K, B>(n)?;
        let k = Layout::array::<K>(geometry.slots()).map_err(|_| overflow)?;
        let v = Layout::array::<V>(geometry.slots()).map_err(|_| overflow)?;
        let m = Layout::array::<u8>(geometry.meta_len()?).map_err(|_| overflow)?;
        let (kv, values) = k.extend(v).map_err(|_| overflow)?;
        let (all, metadata) = kv.extend(m).map_err(|_| overflow)?;
        let request = AllocRequest::try_new(all.pad_to_align()).map_err(|_| overflow)?;
        Ok(Self {
            geometry,
            values,
            metadata,
            request,
        })
    }
}

#[cfg(test)]
#[test]
fn scratch_uses_the_whole_unsigned_slot_domain() {
    fn width(slots: usize) -> usize {
        let plan = IndexPlan::new(1, slots)
            .expect("representable")
            .expect("one entry");
        plan.request().layout().size()
    }

    fn roundtrip<I: Slot>(slot: usize) {
        let Ok(index) = I::try_from(slot) else {
            panic!("index did not fit");
        };
        assert_eq!(index.widen(), slot);
    }

    assert!(matches!(IndexPlan::new(0, 0), Ok(None)));
    assert!(matches!(IndexPlan::new(0, usize::MAX), Ok(None)));
    assert!(matches!(
        IndexPlan::new(1, 0),
        Err(ReserveError::CapacityOverflow)
    ));
    assert!(matches!(
        IndexPlan::new(usize::MAX, usize::MAX),
        Err(ReserveError::CapacityOverflow)
    ));
    assert_eq!(width(1), 2);
    assert_eq!(width(65_535), 2);
    assert_eq!(width(65_536), 2);
    assert_eq!(width(65_537), 4);
    roundtrip::<u16>(0);
    roundtrip::<u16>(65_535);
    roundtrip::<usize>(usize::MAX - 1);
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(width(4_294_967_295), 4);
        assert_eq!(width(4_294_967_296), 4);
        assert_eq!(width(4_294_967_297), 8);
        roundtrip::<u32>(0);
        roundtrip::<u32>(4_294_967_295);
    }
}
