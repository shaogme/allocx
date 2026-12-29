// Shared test transcript, executed against the official and local builders.
use core::hash::{BuildHasher, Hasher};

const SEEDS: [[u64; 4]; 3] = [
    [0; 4],
    [91, 27, 3, u64::MAX],
    [
        0x0123_4567_3dae_2b18,
        0xffad_8921_7765_23da,
        0x5032,
        0x8000_0100_0000_0000,
    ],
];
const LENGTHS: [usize; 39] = [
    0, 1, 2, 3, 4, 7, 8, 9, 15, 16, 17, 31, 32, 33, 47, 48, 49, 63, 64, 65, 79, 80, 81, 127, 128,
    129, 255, 256, 257, 511, 512, 513, 1023, 1024, 1025, 1537, 4095, 4096, 4097,
];
const ANSWERS_PER_SEED: usize = 13 + 4 * LENGTHS.len();

fn typed_answers(mut h: impl Hasher, out: &mut Vec<u64>) {
    out.push(h.finish());
    h.write_u8(0x87);
    out.push(h.finish());
    h.write_u16(0xf17a);
    out.push(h.finish());
    h.write_u32(0x03a9_c046);
    out.push(h.finish());
    h.write_u64(0xbb34_9fca_121f_ea0d);
    out.push(h.finish());
    h.write_u128(0x5dfa_012c_58d0_630a_0c4e_2a65_696f_17d8);
    out.push(h.finish());
    h.write_usize(0x6a23);
    out.push(h.finish());
    h.write_i8(-93);
    out.push(h.finish());
    h.write_i16(-439);
    out.push(h.finish());
    h.write_i32(-66_777);
    out.push(h.finish());
    h.write_i64(-0x55ac_3456_1234);
    out.push(h.finish());
    h.write_i128(i128::MIN + 973);
    out.push(h.finish());
    h.write_isize(0x3b59); // Same input value at every supported pointer width.
    out.push(h.finish());
}

fn byte_answers<B: BuildHasher>(builder: &B, primary: &[u8], suffix: &[u8]) -> [u64; 4] {
    let mut first = builder.build_hasher();
    first.write(primary);
    let one_call = first.finish();

    let mut mixed = builder.build_hasher();
    mixed.write_u16(0x6cde);
    mixed.write(primary);
    let prefix = mixed.finish();
    mixed.write(&[]);
    let with_empty = mixed.finish();
    mixed.write(suffix);
    mixed.write_u64(0x0123_4567_7654_3210);
    [one_call, prefix, with_empty, mixed.finish()]
}

pub(super) struct Transcript;

impl Transcript {
    pub(super) const fn seeds() -> [[u64; 4]; 3] {
        SEEDS
    }

    pub(super) const fn answers_per_seed() -> usize {
        ANSWERS_PER_SEED
    }

    pub(super) fn answers<B: BuildHasher>(builder: &B) -> Vec<u64> {
        let mut out = Vec::with_capacity(ANSWERS_PER_SEED);
        typed_answers(builder.build_hasher(), &mut out);
        let input: Vec<u8> = (0..4161)
            .map(|i: usize| ((i * 197) ^ (i >> 3)) as u8)
            .collect();
        for (i, n) in LENGTHS.into_iter().enumerate() {
            let off = (11 * i) % 31;
            let primary = &input[off..off + n];
            let suffix = &input[48..48 + n / 3];
            out.extend(byte_answers(builder, primary, suffix));
        }
        out
    }
}
