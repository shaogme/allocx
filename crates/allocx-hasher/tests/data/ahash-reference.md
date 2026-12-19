# aHash 0.8.12 oracle fixtures

`ahash-portable.bin` and `ahash-aes-xmm.bin` contain the results of the
same 169 Hasher checkpoints for each of three explicit seed sets, concatenated
as little-endian u64s. The test input and call boundaries are defined in
`ahash-cases.rs`. The generator links the unchanged upstream crate, not this
port. Built-in Rust `Hash` implementations can vary across toolchains and are
tested as a same-build comparison, not included in these fixtures.

To reproduce, point a standalone Rust 2024 Cargo binary at
`ahash-oracle.rs`, add dependency
`ahash = { version = "=0.8.12", default-features = false }`, and use a hosted
x86_64 Rust stable toolchain. Run once per profile:

- portable: `RUSTFLAGS="-Ctarget-cpu=x86-64 -Ctarget-feature=-aes,-ssse3"`
- AES-XMM: `RUSTFLAGS="-Ctarget-cpu=x86-64 -Ctarget-feature=+aes,-ssse3"`
  (run only where AES and SSE2 are available)

Redirect the executable's stdout to the corresponding file. SSSE3 is disabled
on purpose: upstream selects a different data shuffle when built with SSSE3.
Our AES builder keeps the AES-XMM profile fixed. Building the consumer with
a wider baseline must not modify either fixture.
