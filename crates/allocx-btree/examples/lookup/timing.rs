use std::{
    collections::BTreeMap as StdMap, fs::read_to_string, hint::black_box, ops::RangeBounds,
    time::Instant,
};

use crate::input::{Map, Queries, Rng};

pub struct Screen {
    classes: String,
}

#[inline(never)]
fn read_values(map: &Map, batch: &[u32]) {
    for k in batch {
        black_box(map.get(k).map(|v| u64::from(black_box(*v))));
    }
}

fn timed(mut f: impl FnMut()) -> u128 {
    let t = Instant::now();
    f();
    t.elapsed().as_nanos()
}

fn pair(name: &str, mut standard: impl FnMut(), mut allocx: impl FnMut()) {
    standard();
    allocx();
    for i in 0..10 {
        let (s, a) = if i % 2 == 0 {
            let s = timed(&mut standard);
            (s, timed(&mut allocx))
        } else {
            let a = timed(&mut allocx);
            (timed(&mut standard), a)
        };
        println!("sample,{name},{i},{s},{a}");
    }
}

fn ranges<R: Clone + RangeBounds<u32>>(
    name: &str,
    std: &StdMap<u32, u32>,
    map: &Map,
    bounds: &[R],
) {
    for r in bounds {
        assert!(
            std.range(r.clone())
                .eq(map.try_range(r.clone()).expect("valid"))
        );
    }
    pair(
        &format!("{name}/construct"),
        || {
            for b in bounds {
                let _ = black_box(std.range(black_box(b.clone())));
            }
        },
        || {
            for b in bounds {
                black_box(map.try_range(black_box(b.clone())).expect("valid"));
            }
        },
    );
    pair(
        &format!("{name}/first"),
        || {
            for b in bounds {
                black_box(std.range(black_box(b.clone())).next());
            }
        },
        || {
            for b in bounds {
                black_box(map.try_range(black_box(b.clone())).expect("valid").next());
            }
        },
    );
    pair(
        &format!("{name}/consume"),
        || {
            for b in bounds {
                black_box(
                    std.range(black_box(b.clone()))
                        .map(|(_, v)| u64::from(*v))
                        .sum::<u64>(),
                );
            }
        },
        || {
            for b in bounds {
                black_box(
                    map.try_range(black_box(b.clone()))
                        .expect("valid")
                        .map(|(_, v)| u64::from(*v))
                        .sum::<u64>(),
                );
            }
        },
    );
}

impl Screen {
    pub fn new(file: &str, header: &str) -> Self {
        let classes = read_to_string(file).expect("class list");
        assert_eq!(classes.lines().next(), Some(header));
        Self { classes }
    }

    pub fn run(&self, history: &str, map: &mut Map, keys: &[u32], mut samples: Queries) {
        let mut std = StdMap::new();
        for &k in keys {
            std.insert(k, k * 17);
        }
        assert!(map.iter().eq(std.iter()));
        for row in self.classes.lines().skip(1) {
            let mut fields = row.split(',');
            if fields.next() != Some(history) {
                continue;
            }
            let label = fields.next().expect("class");
            let batch = fields.map(|s| s.parse().expect("key")).collect();
            samples.push((label.into(), batch));
        }
        let mut stems = Vec::new();
        let mut separators = Vec::new();
        for (label, batch) in samples {
            let name = format!("{history}/{label}");
            assert_eq!(batch.len(), Rng::batch());
            for k in &batch {
                assert_eq!(map.get(k), std.get(k));
            }
            pair(
                &name,
                || {
                    for k in &batch {
                        black_box(std.get(k).map(|v| u64::from(black_box(*v))));
                    }
                },
                || read_values(map, &batch),
            );
            if label == "shuffled" {
                pair(
                    &format!("{history}/contains"),
                    || {
                        for k in &batch {
                            black_box(std.contains_key(k));
                        }
                    },
                    || {
                        for k in &batch {
                            black_box(map.contains_key(k));
                        }
                    },
                );
                pair(
                    &format!("{history}/get"),
                    || {
                        for k in &batch {
                            black_box(std.get(k));
                        }
                    },
                    || {
                        for k in &batch {
                            black_box(map.get(k));
                        }
                    },
                );
                pair(
                    &format!("{history}/get-mut"),
                    || {
                        for k in &batch {
                            black_box(std.get_mut(k));
                        }
                    },
                    || {
                        for k in &batch {
                            black_box(map.get_mut(k));
                        }
                    },
                );
                stems.extend_from_slice(&batch[..512]);
            } else if label == "internal" {
                separators.extend(batch[..512].iter().map(|&k| k..k + 1));
            }
        }
        assert_eq!(separators.len(), 512);
        ranges(&format!("{history}/separator"), &std, map, &separators);
        ranges(&format!("{history}/left"), &std, map, &[..0_u32; 512]);
        let end = 2 * keys.len() as u32;
        for label in ["outside", "equal", "gap", "one", "eight"] {
            let bounds = stems
                .iter()
                .map(|&k| match label {
                    "outside" => end + k..end + k + 129,
                    "equal" => k..k,
                    "gap" => k + 1..k + 2,
                    "one" => k..k + 1,
                    _ => k..k + 16,
                })
                .collect::<Vec<_>>();
            ranges(&format!("{history}/{label}"), &std, map, &bounds);
        }
    }
}
