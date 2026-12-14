"""Rebuild independent candidates in a scratch archive of ecb2bc7."""
from pathlib import Path
from shutil import copy
import sys

dest, variant = Path(sys.argv[1]), sys.argv[2]
source = Path("crates/allocx-btree/src")
if variant == "F1":
    copy(source / 'iter.rs', dest / 'iter.rs')
elif variant == "F2":
    text = (source / 'iter.rs').read_text()
    start, end = text.index('    fn partition<'), text.index('                low = middle + 1;')
    text = text[:start] + """    fn precedes<K: Borrow<Q>, V>(&self, node: NodePtr<K, V>, slot: usize) -> bool {
        debug_assert!(slot < node.len());
        // SAFETY: Both callers restrict slot to the initialized key prefix.
        // All comparisons finish before the range can yield any values.
        let key = unsafe { &*node.key(slot) };
        let order = key.borrow().cmp(self.query);
        order == Ordering::Less || (self.upper && order == Ordering::Equal)
    }

    // At a shared node an ordered end cannot precede the start gap. Check
    // the key immediately to its right, if any, before searching the tail.
    // Even a changing Ord only selects a gap in start..=len.
    fn end_gap<K: Borrow<Q>, V>(&self, node: NodePtr<K, V>, start: usize) -> usize {
        if start == node.len() || !self.precedes(node, start) {
            return start;
        }
        self.partition(node, start + 1)
    }

    fn partition<K: Borrow<Q>, V>(&self, node: NodePtr<K, V>, mut low: usize) -> usize {
        let mut high = node.len();
        while low < high {
            let middle = low + (high - low) / 2;
            if self.precedes(node, middle) {
""" + text[end:]
    text = text.replace('bound.partition(node)', 'bound.partition(node, 0)')
    text = text.replace("""            let i = left.partition(node);
            let j = right.partition(node);
            if i > j {
                // Reversed physical gaps from an inconsistent comparator.
                return;
            }
""", """            let i = left.partition(node, 0);
            let j = right.end_gap(node, i);
""")
    (dest / 'iter.rs').write_text(text)
elif variant == "E1":
    p = dest / "search.rs"
    s = p.read_text()
    s = s[:s.index('    fn search_node<')] + s[s.index('    fn read_node<'):]
    p.write_text(s.replace('Self::search_node(', 'Self::read_node('))
else:
    raise ValueError(variant)
