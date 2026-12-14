"""Instrument a disposable archive only. The counters are absent from timing builds."""
from pathlib import Path
import sys

root = Path(sys.argv[1])
lib = root / 'src'
example = root / 'examples/cost'
example.mkdir()
text = (root/'examples/lookup/input.rs').read_text()
text = text.replace('let addr =', 'allocx_btree::tick(6,1); let addr =')
(example/'input.rs').write_text(text)
(example/'main.rs').write_text(Path(__file__).with_name('cost.rs').read_text())
with (lib / 'lib.rs').open('a') as out:
    out.write('''
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};
static COST: [AtomicUsize; 9] = [const { AtomicUsize::new(0) }; 9];
pub fn tick(i: usize, n: usize) { COST[i].fetch_add(n, Relaxed); }
pub fn take() -> [usize; 9] { core::array::from_fn(|i| COST[i].swap(0, Relaxed)) }
''')


def inject(file, signature, code):
    p = lib / (file + '.rs')
    text = p.read_text()
    assert text.count(signature) == 1, signature
    where = text.index('{', text.index(signature)) + 1
    p.write_text(text[:where] + '\n' + code + text[where:])


inject('iter', 'fn push(&mut self, node:', 'crate::tick(0,1);')
inject('node', 'fn child(self,', 'crate::tick(1,1);')
inject('iter', 'fn separator<', 'crate::tick(2,1);')
inject('search', 'fn push(&mut self, frame:', 'crate::tick(3,1);')
for name, ty in [('keys', 'K'), ('values', 'V'), ('children', 'Self')]:
    for method in [f'copy_{name}', f'move_{name}_from']:
        inject('node', f'fn {method}(', f'crate::tick(4,count*core::mem::size_of::<{ty}>());')
inject('ops', 'fn collapse_root(', 'crate::tick(5,1);')

inject('ops', 'fn remove_at(', 'crate::tick(7,usize::from(!found_node.is_leaf()));')
p = lib / 'ops.rs'
s = p.read_text().replace('let old_value = node.take_value(index);', 'crate::tick(8,usize::from(!node.is_leaf())); let old_value = node.take_value(index);')
p.write_text(s)
