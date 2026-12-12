use std::{cmp::Ordering, fmt::Debug, hint::black_box, mem::size_of};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct WideKey([u64; 4]);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct WideValue([u64; 4]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CostlyKey(u32);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum WorkloadFamily {
    StandardMap,
    StandardSet,
    CostlyOrdMap,
    LayoutMap4By4,
    LayoutMap4By32,
    LayoutMap32By4,
    LayoutMap32By32,
    LayoutSet4,
    LayoutSet32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct WorkloadProfile {
    family: WorkloadFamily,
    items: usize,
    standard_tree_bytes: usize,
    allocx_tree_bytes: usize,
    input_buffer_bytes: usize,
}

impl WideKey {
    pub(crate) fn from_index(index: u32) -> Self {
        let value = u64::from(index) * 2;
        Self([value, value ^ 0x55, value ^ 0xaa, value])
    }

    pub(crate) fn from_miss_index(index: u32) -> Self {
        let value = u64::from(index) * 2 + 1;
        Self([value, value ^ 0x55, value ^ 0xaa, value])
    }
}

impl CostlyKey {
    pub(crate) fn from_index(index: u32) -> Self {
        Self(index * 2)
    }

    pub(crate) fn from_miss_index(index: u32) -> Self {
        Self(index * 2 + 1)
    }
}

impl WideValue {
    pub(crate) fn from_index(index: u32) -> Self {
        let value = u64::from(index);
        Self([value, value.wrapping_mul(3), value.wrapping_mul(5), value])
    }

    pub(crate) fn observe(&self) -> u64 {
        black_box(self.0[0]) ^ black_box(self.0[1]) ^ black_box(self.0[2]) ^ black_box(self.0[3])
    }
}

impl Ord for CostlyKey {
    fn cmp(&self, other: &Self) -> Ordering {
        let mut checksum = self.0 ^ other.0;
        for round in 0..32 {
            checksum = checksum.rotate_left(3) ^ round;
        }
        black_box(checksum);
        self.0.cmp(&other.0)
    }
}

impl PartialOrd for CostlyKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl WorkloadFamily {
    pub(super) const ALL: [Self; 9] = [
        Self::StandardMap,
        Self::StandardSet,
        Self::CostlyOrdMap,
        Self::LayoutMap4By4,
        Self::LayoutMap4By32,
        Self::LayoutMap32By4,
        Self::LayoutMap32By32,
        Self::LayoutSet4,
        Self::LayoutSet32,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::StandardMap => "standard-map",
            Self::StandardSet => "standard-set",
            Self::CostlyOrdMap => "costly-ord-map",
            Self::LayoutMap4By4 => "layout-map-k4-v4",
            Self::LayoutMap4By32 => "layout-map-k4-v32",
            Self::LayoutMap32By4 => "layout-map-k32-v4",
            Self::LayoutMap32By32 => "layout-map-k32-v32",
            Self::LayoutSet4 => "layout-set-k4",
            Self::LayoutSet32 => "layout-set-k32",
        }
    }

    pub(super) fn key_bytes(self) -> usize {
        match self {
            Self::StandardMap | Self::StandardSet | Self::CostlyOrdMap => 4,
            Self::LayoutMap4By4 | Self::LayoutMap4By32 | Self::LayoutSet4 => 4,
            Self::LayoutMap32By4 | Self::LayoutMap32By32 | Self::LayoutSet32 => 32,
        }
    }

    pub(super) fn value_bytes(self) -> usize {
        match self {
            Self::CostlyOrdMap | Self::LayoutMap4By32 | Self::LayoutMap32By32 => 32,
            Self::StandardMap
            | Self::StandardSet
            | Self::LayoutMap4By4
            | Self::LayoutMap32By4
            | Self::LayoutSet4
            | Self::LayoutSet32 => 4,
        }
    }

    pub(super) fn is_set(self) -> bool {
        matches!(
            self,
            Self::StandardSet | Self::LayoutSet4 | Self::LayoutSet32
        )
    }

    pub(super) fn input_buffer_bytes(self, items: usize) -> usize {
        let key_bytes = self.key_bytes();
        let value_bytes = if self.is_set() { 0 } else { self.value_bytes() };
        let entry_bytes = key_bytes.saturating_add(value_bytes);
        match self {
            Self::StandardMap | Self::StandardSet => items.saturating_mul(20),
            Self::CostlyOrdMap => items
                .saturating_mul(entry_bytes.saturating_mul(2))
                .saturating_add(items.saturating_mul(key_bytes.saturating_mul(5))),
            Self::LayoutMap4By4
            | Self::LayoutMap4By32
            | Self::LayoutMap32By4
            | Self::LayoutMap32By32 => {
                let query_items = items.min(4_096);
                let mutation_items = items.min(512);
                let layout_buffers = items
                    .saturating_mul(entry_bytes)
                    .saturating_add(query_items.saturating_mul(key_bytes).saturating_mul(4))
                    .saturating_add(mutation_items.saturating_mul(entry_bytes).saturating_mul(4))
                    .saturating_add(items.saturating_mul(size_of::<usize>()))
                    .saturating_add(
                        query_items
                            .saturating_mul(size_of::<usize>())
                            .saturating_mul(4),
                    )
                    .saturating_add(
                        mutation_items
                            .saturating_mul(size_of::<usize>())
                            .saturating_mul(4),
                    );
                if self == Self::LayoutMap32By32 {
                    let wide_key_value_buffers = items
                        .saturating_mul(entry_bytes.saturating_mul(2))
                        .saturating_add(items.saturating_mul(key_bytes.saturating_mul(5)));
                    layout_buffers.max(wide_key_value_buffers)
                } else {
                    layout_buffers
                }
            }
            Self::LayoutSet4 | Self::LayoutSet32 => {
                let query_items = items.min(4_096);
                let mutation_items = items.min(512);
                items
                    .saturating_mul(key_bytes)
                    .saturating_add(query_items.saturating_mul(key_bytes).saturating_mul(4))
                    .saturating_add(mutation_items.saturating_mul(key_bytes).saturating_mul(4))
                    .saturating_add(items.saturating_mul(size_of::<usize>()))
                    .saturating_add(
                        query_items
                            .saturating_mul(size_of::<usize>())
                            .saturating_mul(4),
                    )
                    .saturating_add(
                        mutation_items
                            .saturating_mul(size_of::<usize>())
                            .saturating_mul(4),
                    )
            }
        }
    }
}

impl WorkloadProfile {
    pub(super) fn new(
        family: WorkloadFamily,
        items: usize,
        standard_tree_bytes: usize,
        allocx_tree_bytes: usize,
    ) -> Self {
        Self::from_record(
            family,
            items,
            standard_tree_bytes,
            allocx_tree_bytes,
            family.input_buffer_bytes(items),
        )
    }

    pub(super) fn from_record(
        family: WorkloadFamily,
        items: usize,
        standard_tree_bytes: usize,
        allocx_tree_bytes: usize,
        input_buffer_bytes: usize,
    ) -> Self {
        Self {
            family,
            items,
            standard_tree_bytes,
            allocx_tree_bytes,
            input_buffer_bytes,
        }
    }

    pub(super) fn family(&self) -> WorkloadFamily {
        self.family
    }

    pub(super) fn items(&self) -> usize {
        self.items
    }

    pub(super) fn standard_tree_bytes(&self) -> usize {
        self.standard_tree_bytes
    }

    pub(super) fn allocx_tree_bytes(&self) -> usize {
        self.allocx_tree_bytes
    }

    pub(super) fn input_buffer_bytes(&self) -> usize {
        self.input_buffer_bytes
    }

    pub(super) fn effective_working_set_bytes(&self) -> usize {
        self.standard_tree_bytes
            .saturating_add(self.allocx_tree_bytes)
            .saturating_add(self.input_buffer_bytes)
    }

    pub(super) fn tree_minimum_bytes(&self) -> usize {
        self.standard_tree_bytes.min(self.allocx_tree_bytes)
    }
}
