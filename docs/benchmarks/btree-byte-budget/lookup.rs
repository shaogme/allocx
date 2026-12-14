// Appended to map.rs only in a private copy by search.py. This lookup
// keeps the same allocated nodes for every algorithm. A bad strategy can
// return a wrong result but cannot select an uninitialized slot/edge.
impl<K, V, A: Release> BTreeMap<K, V, A> {
    pub fn lab_get(
        &self,
        query: &K,
        find: impl Fn(&[K], &K) -> Result<usize, usize>,
    ) -> Option<&V> {
        use core::slice::from_raw_parts;

        let mut node = self.root?;
        loop {
            let len = node.len();
            // SAFETY: A shared map keeps the initialized key prefix live and
            // immovable. The slice excludes spare slots, including on a leaf.
            let keys = unsafe { from_raw_parts(node.keys_pointer(), len) };
            match find(keys, query) {
                Ok(i) if i < len => {
                    // SAFETY: Every key in this prefix has a live value, also
                    // protected by the shared map borrow.
                    return Some(unsafe { &*node.value(i) });
                }
                Err(i) if i <= len && !node.is_leaf() => node = node.child(i)?,
                _ => return None,
            }
        }
    }
}
