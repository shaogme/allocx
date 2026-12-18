use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufWriter, Write},
};

use allocx_btree::BTreeDiagnostics;

use crate::input::{BATCH, Map, Queries, Rng};

pub struct Profile {
    writer: BufWriter<File>,
}

impl Profile {
    pub fn new(file: &str, header: &str) -> Self {
        let mut writer = BufWriter::new(File::create(file).expect("create classes"));
        writeln!(writer, "{header}").expect("write");
        Self { writer }
    }

    pub fn record(&mut self, history: &str, map: &Map, keys: &[u32], mut samples: Queries) {
        let shape = map.diagnostic_structure();
        let changes = BTreeDiagnostics::snapshot();
        println!("shape,{history},splits={},{shape:?}", changes.splits);
        BTreeDiagnostics::reset();
        let mut classes: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        for &key in keys {
            map.diagnostic_search(&key, |s| {
                if s.found {
                    if s.leaf {
                        let label = if s.slot == 0 {
                            "leaf-first"
                        } else if s.slot + 1 == s.entries {
                            "leaf-last"
                        } else {
                            "leaf-middle"
                        };
                        classes.entry(label.into()).or_default().push(key);
                    } else {
                        classes.entry("internal".into()).or_default().push(key);
                        // Odd keys fall in the gaps next to actual separator keys.
                        let gap = format!("gap-depth-{}", s.depth);
                        classes.entry(gap).or_default().push(key + 1);
                    }
                }
            });
        }
        assert_eq!(
            classes["internal"].len(),
            shape
                .internal_payload
                .as_ref()
                .expect("classic payload")
                .entries
        );
        for (name, mut group) in classes {
            let count = group.len();
            println!("available,{history},{name},{count}");
            group.sort_unstable();
            // Mix low and high ranks. Small classes deliberately cycle.
            let mut rng = Rng::new(0xfa81_127b_6115_d50f);
            rng.shuffle(&mut group);
            let batch: Vec<_> = group.iter().copied().cycle().take(BATCH).collect();
            write!(self.writer, "{history},{name}").expect("write");
            for k in &batch {
                write!(self.writer, ",{k}").expect("write");
            }
            writeln!(self.writer).expect("newline");
            samples.push((name, batch));
        }
        self.writer.flush().expect("flush");
        for (name, batch) in samples {
            let mut visits = BTreeMap::new();
            let mut hits = 0;
            let mut comparisons = 0;
            for k in batch {
                map.diagnostic_search(&k, |s| {
                    *visits.entry((s.depth, s.entries)).or_insert(0) += 1;
                    // Recover the exact binary-search trace from the terminal
                    // hit/gap. Tests independently observe actual comparator calls.
                    let mut low = 0;
                    let mut high = s.entries;
                    while low < high {
                        comparisons += 1;
                        let mid = low + (high - low) / 2;
                        if mid == s.slot && s.found {
                            break;
                        }
                        if mid < s.slot {
                            low = mid + 1;
                        } else {
                            high = mid;
                        }
                    }
                    hits += usize::from(s.found && !s.leaf);
                });
            }
            println!("path,{history}/{name},{hits},{comparisons},{visits:?}");
        }
    }
}
