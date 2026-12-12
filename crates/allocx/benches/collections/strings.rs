use std::{hint::black_box, string::String as StdString, time::Instant};

use allocx::{core::Release, string::String as AllocxString};

use crate::common::{Harness, ResizeSystemAllocator, SystemAllocator};

const PAYLOAD_COUNTS: [usize; 2] = [1, 32];
const UTF8_PAYLOAD: &str = "界";

struct StringCase {
    label: &'static str,
    initial: String,
    payload: String,
    chars_per_payload: usize,
}

pub(crate) struct Suite;

impl Suite {
    pub(crate) fn run(harness: &Harness) {
        let byte_target = harness.cache_items().max(128);
        for case in string_cases(byte_target) {
            for payload_count in PAYLOAD_COUNTS {
                let text = repeated_payload(&case.payload, payload_count);
                let chunks = (byte_target / text.len()).max(1);
                harness.run_growth_pair(
                    &format!(
                        "string/{}/append-growing/payload-{payload_count}-chars-{}-bytes/{chunks}-chunks",
                        case.label,
                        text.len()
                    ),
                    || std_string_append(&text, chunks),
                    || std_string_append(&text, chunks),
                    || allocx_string_append(&text, chunks, SystemAllocator::new()),
                );
                harness.run_growth_pair(
                    &format!(
                        "string/{}/append-growing/resize-override/payload-{payload_count}-chars-{}-bytes/{chunks}-chunks",
                        case.label,
                        text.len()
                    ),
                    || std_string_append(&text, chunks),
                    || std_string_append(&text, chunks),
                    || allocx_string_append(&text, chunks, ResizeSystemAllocator::new()),
                );
                for (label, position) in string_positions(&case.initial) {
                    let remove_position =
                        string_remove_positions(&case.initial, &text)[label_index(label)];
                    harness.run_pair(
                        &format!(
                            "string/{}/insert-{label}/payload-{payload_count}-chars-{}-bytes",
                            case.label,
                            text.len()
                        ),
                        || std_string_insert(&case.initial, position, &text),
                        || allocx_string_insert(&case.initial, position, &text),
                    );
                    harness.run_pair(
                        &format!(
                            "string/{}/remove-{label}/payload-{payload_count}-chars-{}-bytes",
                            case.label,
                            text.len()
                        ),
                        || {
                            std_string_remove(
                                &case.initial,
                                remove_position,
                                payload_count * case.chars_per_payload,
                            )
                        },
                        || {
                            allocx_string_remove(
                                &case.initial,
                                remove_position,
                                payload_count * case.chars_per_payload,
                            )
                        },
                    );
                }
            }
        }
    }
}

impl StringCase {
    fn new(label: &'static str, unit: &str, payload: &str, byte_target: usize) -> Self {
        let repetitions = byte_target / unit.len().max(1);
        Self {
            label,
            initial: unit.repeat(repetitions.max(16)),
            payload: payload.to_owned(),
            chars_per_payload: payload.chars().count(),
        }
    }
}

fn string_cases(byte_target: usize) -> [StringCase; 2] {
    [
        StringCase::new("ascii", "a", "x", byte_target),
        StringCase::new("multi-byte-utf8", UTF8_PAYLOAD, UTF8_PAYLOAD, byte_target),
    ]
}

fn string_positions(value: &str) -> [(&'static str, usize); 3] {
    let middle = value.floor_char_boundary(value.len() / 2);
    [("head", 0), ("middle", middle), ("tail", value.len())]
}

fn repeated_payload(payload: &str, count: usize) -> String {
    payload.repeat(count)
}

fn label_index(label: &str) -> usize {
    match label {
        "head" => 0,
        "middle" => 1,
        _ => 2,
    }
}

fn string_remove_positions(value: &str, payload: &str) -> [usize; 3] {
    let total_chars = value.chars().count();
    let available_start = total_chars.saturating_sub(payload.chars().count());
    let middle_char = available_start / 2;
    let middle = byte_index_for_char(value, middle_char);
    let tail = byte_index_for_char(value, available_start);
    [0, middle, tail]
}

fn byte_index_for_char(value: &str, index: usize) -> usize {
    value
        .char_indices()
        .nth(index)
        .map(|(byte_index, _)| byte_index)
        .unwrap_or(value.len())
}

fn std_string_append(payload: &str, chunks: usize) -> u128 {
    let mut value = StdString::new();
    let start = Instant::now();
    for _ in 0..chunks {
        value.push_str(payload);
    }
    black_box(value.as_str());
    start.elapsed().as_nanos()
}

fn allocx_string_append<A: Release>(payload: &str, chunks: usize, allocator: A) -> u128 {
    let mut value = AllocxString::new_in(allocator);
    let start = Instant::now();
    for _ in 0..chunks {
        value.try_push_str(payload).expect("String append");
    }
    black_box(value.as_str());
    start.elapsed().as_nanos()
}

fn std_string_insert(initial: &str, index: usize, payload: &str) -> u128 {
    let mut value = initial.to_owned();
    value.reserve(payload.len());
    let start = Instant::now();
    value.insert_str(index, payload);
    black_box(value.as_str());
    start.elapsed().as_nanos()
}

fn allocx_string_insert(initial: &str, index: usize, payload: &str) -> u128 {
    let mut value = AllocxString::try_from_str_in(initial, SystemAllocator::new())
        .expect("String insertion setup");
    value
        .try_reserve(payload.len())
        .expect("String insertion reserve");
    let start = Instant::now();
    value.try_insert_str(index, payload).expect("String insert");
    black_box(value.as_str());
    start.elapsed().as_nanos()
}

fn std_string_remove(initial: &str, index: usize, chars: usize) -> u128 {
    let mut value = initial.to_owned();
    let start = Instant::now();
    for _ in 0..chars {
        black_box(value.remove(index));
    }
    black_box(value.as_str());
    start.elapsed().as_nanos()
}

fn allocx_string_remove(initial: &str, index: usize, chars: usize) -> u128 {
    let mut value = AllocxString::try_from_str_in(initial, SystemAllocator::new())
        .expect("String removal setup");
    let start = Instant::now();
    for _ in 0..chars {
        black_box(value.remove(index).expect("String remove"));
    }
    black_box(value.as_str());
    start.elapsed().as_nanos()
}
