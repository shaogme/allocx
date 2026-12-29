//! Structural edit of a contiguous band. Reuse unchanged subtrees by moving
//! their owning edges, not by traversing or rebuilding their payload.
mod band;
mod storage;
#[cfg(test)]
mod tests;

use core::mem::replace;

use allocx_core::Release;

use crate::{
    backend::Root,
    plus::{
        node::{Geometry, NodeEdge, NodeKind, NodePtr},
        storage::TreeStorage,
        window_paths::Gap,
    },
    run::RunEditError,
};

use self::{
    band::{Band, Branches, Leaves},
    storage::{Parts, Spares},
};

pub(super) struct LocalEdit<K, V> {
    leaves: Leaves<K, V>,
    levels: [Option<Branches<K, V>>; Geometry::max_path()],
    depth: usize,
    extra_root: bool,
    height: usize,
}

impl<K, V> LocalEdit<K, V> {
    pub(super) fn between(
        root: NodePtr<K, V>,
        lo: Gap<K, V>,
        last: Gap<K, V>,
        incoming: usize,
    ) -> Result<Self, RunEditError> {
        let mut band = Band::new(root, lo.at(), last.at());
        let leaves = Leaves::plan(&mut band, lo.offset(), last.offset(), incoming)?;
        let mut count = leaves.outputs();
        let mut plan = Self {
            leaves,
            levels: [const { None }; Geometry::max_path()],
            depth: 0,
            extra_root: false,
            height: 0,
        };
        while !band.is_whole() {
            let (left, right) = band.lift()?;
            let layer = Branches::plan(&mut band, left, right, count)?;
            count = layer.outputs();
            let next = plan
                .levels
                .get_mut(plan.depth)
                .ok_or(RunEditError::InvalidWindow)?;
            plan.height = plan.depth + usize::from(!layer.promotes());
            *next = Some(layer);
            plan.depth += 1;
        }
        plan.extra_root = count > 1;
        plan.height += usize::from(plan.extra_root);
        if plan.height > Geometry::max_height() {
            return Err(RunEditError::capacity_overflow());
        }
        Ok(plan)
    }

    pub(super) fn commit<A: Release>(
        self,
        allocator: &A,
        root: &mut Root<NodeEdge<K, V>>,
        len: usize,
        slots: &mut [Option<(K, V)>],
    ) -> Result<(), RunEditError> {
        let mut nodes = Spares::new();
        nodes.reserve(allocator, NodeKind::Leaf, self.leaves.outputs())?;
        for layer in self.levels.iter().flatten() {
            nodes.reserve(allocator, NodeKind::Internal, layer.reservations())?;
        }
        if self.extra_root {
            nodes.reserve(allocator, NodeKind::Internal, 1)?;
        }
        // All recoverable exits are above this line. The old root remains the
        // single retirement owner: child slots we transfer become holes in its
        // otherwise intact owning hierarchy. Leaf links do not own any nodes.
        let old = replace(root, Root::empty()).into_node();
        let mut output = self.leaves.fill(slots, &mut nodes);
        for layer in self.levels.into_iter().flatten() {
            output = layer.fill(output, &mut nodes);
        }
        if self.extra_root {
            output = Parts::parent(output, nodes.take());
        }
        *root = Root::new(
            output.into_root(),
            len,
            if len == 0 { 0 } else { self.height },
        );

        // The only user Drop calls are below publication. The existing drop
        // guard handles holes, ignores leaf links and returns all old shells
        // without additional user callbacks if a retired value unwinds.
        if let Some(old) = old {
            TreeStorage::drop_subtree(allocator, old);
        }
        Ok(())
    }
}
