use core::{
    fmt::{self, Debug, Formatter},
    hash::{Hash, Hasher},
    marker::PhantomData,
    num::NonZeroU32,
};

/// The tag for maps that do not distinguish separate key types.
pub struct DefaultTag;

/// A copyable, table-relative handle; it neither borrows a value nor owns a block.
///
/// Equality and hashing use only the slot and its generation. A key from another
/// table with the same tag can match a live entry there. Use different tags to
/// prevent mixing keys for different purposes; tags don't identify instances.
///
/// ```compile_fail,E0308
/// use allocx_core::Release;
/// use allocx_slotmap::{SlotKey, SlotMap};
///
/// enum Vertex {}
/// enum Edge {}
///
/// fn wrong<A: Release>(vertices: &SlotMap<u32, A, SlotKey<Vertex>>, edge: SlotKey<Edge>) {
///     let _ = vertices.get(edge);
/// }
/// ```
pub struct SlotKey<Tag = DefaultTag> {
    index: u32,
    generation: NonZeroU32,
    tag: PhantomData<fn(Tag) -> Tag>,
}

/// A role-specific wrapper for an opaque, complete slot key.
///
/// Conversions should be side-effect free and inverse. The table validates
/// the actual returned slot and generation, not this trait's semantics.
/// A `SlotKey<Role>` is the identity implementation. To give APIs their own
/// nominal key type without exposing an integer constructor:
///
/// ```
/// use allocx_bench::HostSystem;
/// use allocx_slotmap::{MapKey, SlotKey, SlotMap};
///
/// struct PlayerRole;
/// #[derive(Copy, Clone)]
/// #[repr(transparent)]
/// struct PlayerId(SlotKey<PlayerRole>);
/// impl MapKey for PlayerId {
///     type Tag = PlayerRole;
///     fn from_slot(k: SlotKey<PlayerRole>) -> Self { Self(k) }
///     fn into_slot(self) -> SlotKey<PlayerRole> { self.0 }
/// }
/// let mut players = SlotMap::<_, _, PlayerId>::with_key_in(HostSystem);
/// let id: PlayerId = players.try_insert(23u32).expect("room");
/// assert_eq!(players.remove(id), Some(23));
/// ```
pub trait MapKey: Copy {
    /// Static identity namespace of the opaque key.
    type Tag;

    /// Encodes a key issued by a map.
    fn from_slot(raw: SlotKey<Self::Tag>) -> Self;

    /// Returns the complete identity; a slot index alone is insufficient.
    fn into_slot(self) -> SlotKey<Self::Tag>;
}

impl<Tag> SlotKey<Tag> {
    /// Position within the issuing table's slot span, suitable for temporary side data.
    ///
    /// This does not test liveness. A different generation can use the same
    /// position; use the full key and the table to check identity.
    #[inline]
    pub const fn slot_index(self) -> usize {
        self.index as usize
    }

    pub(super) const fn new(index: u32, generation: NonZeroU32) -> Self {
        Self {
            index,
            generation,
            tag: PhantomData,
        }
    }

    pub(super) const fn index(self) -> u32 {
        self.index
    }

    pub(super) const fn generation(self) -> NonZeroU32 {
        self.generation
    }
}

impl<Tag> MapKey for SlotKey<Tag> {
    type Tag = Tag;

    #[inline]
    fn from_slot(raw: Self) -> Self {
        raw
    }

    #[inline]
    fn into_slot(self) -> Self {
        self
    }
}

impl<Tag> Copy for SlotKey<Tag> {}

impl<Tag> Clone for SlotKey<Tag> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Tag> PartialEq for SlotKey<Tag> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index && self.generation == other.generation
    }
}

impl<Tag> Eq for SlotKey<Tag> {}

impl<Tag> Hash for SlotKey<Tag> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.index.hash(state);
        self.generation.hash(state);
    }
}

impl<Tag> Debug for SlotKey<Tag> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlotKey")
            .field("slot", &self.index)
            .field("generation", &self.generation)
            .finish()
    }
}
