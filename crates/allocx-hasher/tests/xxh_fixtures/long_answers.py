"""Emit extra XXH3-64 test vectors using a compiled xxHash v0.8.3 shared library."""
import ctypes
import sys

reference = ctypes.CDLL(sys.argv[1]).XXH3_64bits_withSeed
reference.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_uint64]
reference.restype = ctypes.c_uint64
mask = (1 << 64) - 1
state = 0x960abc2184bd2735

def next_word():
    global state
    state ^= state << 13 & mask
    state ^= state >> 7
    state ^= state << 17 & mask
    return state

lengths = (241, 255, 256, 257, 1023, 1024, 1025, 4095, 4096, 4097,
           8193, 32767, 65535, 65536, 65537, 262143, 1048575, 2097152)
buf = ctypes.create_string_buffer(bytes(next_word() & 255 for _ in range((1 << 21) + 64)))
print("[")
for n in lengths:
    offset = next_word() % 64
    seed = next_word()
    answer = reference(ctypes.addressof(buf) + offset, n, seed)
    print(f"    ({n}, {offset}, 0x{seed:016x}, 0x{answer:016x}),")
print("]")
