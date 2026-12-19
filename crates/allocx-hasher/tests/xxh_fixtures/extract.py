"""Extract XXH3-64 known answers from the upstream xxHash v0.8.3 header."""

from pathlib import Path
import re
import struct
import sys

header = Path(sys.argv[1]).read_text(encoding="utf8")
array = header.split("XSUM_XXH3_testdata[]", 1)[1].split("};", 1)[0]
rows = re.findall(r"\{\s*(\d+),\s*(0x[\dA-Fa-f]+)ULL,\s*(0x[\dA-Fa-f]+)ULL\s*\}", array)
assert len(rows) == 8322
data = bytearray()
for i, (n, seed, digest) in enumerate(rows):
    assert int(n) == i // 2 and int(seed, 16) == (0, 0x9E3779B185EBCA8D)[i % 2]
    data += struct.pack("<Q", int(digest, 16))
Path(sys.argv[2]).write_bytes(data)
