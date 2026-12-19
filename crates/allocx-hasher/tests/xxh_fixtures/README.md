# XXH3-64 0.8.3 known answers

`v083.bin` contains the 8,322 little-endian 64-bit results in upstream
`tests/sanity_test_vectors.h`, array `XSUM_XXH3_testdata`. It is the
XXH3-64 one-shot seeded table, **not** XXH64 or XXH3-128. Source:
https://github.com/Cyan4973/xxHash/blob/e626a72bc2321cd320e953a0ccf1584cad60f363/tests/sanity_test_vectors.h
(tag v0.8.3). The two seeds alternate; lengths increase from 0 through
4,160. The tests generate the published input byte sequence independently.
To verify or rebuild the fixture, run
`python3 extract.py /path/to/sanity_test_vectors.h /path/to/v083.bin`.
The extractor checks every length and seed before emitting an answer.

`long_answers.inc` adds independent random seeds, offsets, multi-block tails and
inputs up to 2 MiB. Run `python3 long_answers.py /path/to/libxxhash.so` with
a default shared build of the same upstream v0.8.3 to print this Rust array.
Normal Cargo tests use both fixtures offline without a C compiler or Python.
