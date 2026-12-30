# Platform C header contracts

Run from the repository root with a compiler for the requested target:

```sh
sh scripts/check-sys-abi.sh x86_64-unknown-linux-gnu cc
sh scripts/check-sys-abi.sh aarch64-unknown-linux-gnu aarch64-unknown-linux-gnu-gcc
sh scripts/check-sys-abi.sh x86_64-pc-windows-gnu x86_64-w64-mingw32-gcc
```

The compiler must support GNU C type-compatibility assertions. Additional compiler
arguments, for example a target sysroot, go after the compiler executable.
The fixture rejects a mismatched architecture instead of checking the host
headers under a cross-target label.

* [Linux GNU](linux-gnu.c): pthread key type and callback/read/write signatures,
  private futex operations, LP64 thread CPU clock, architecture-specific futex/exit/NUMA numbers, and the x86-64 PMU request layout.
* [Windows GNU](windows-gnu.c): FLS, address waiting, last-error and fast-fail
  contracts, plus the size, alignment and offsets of SYSTEM_INFO and the virtual
  allocation/free ABI.

These checks compile against the installed target headers without linking or
executing target code. The script prints the compiler target/version and
libc/SDK header version macros. They complement the Rust structure assertions,
native/emulated behavior tests and [CPU-specific proof script](../../scripts/check-sys-cpu.sh);
they do not imply OS permission, native execution, or validation of musl, Bionic,
Microsoft's MSVC headers or 32-bit Windows ABI.

## Verified header combinations for the initial boundary migration

| Target argument | Compiler-reported target | GCC | Target headers | Static assertions |
| --- | --- | --- | --- | --- |
| x86_64-unknown-linux-gnu | x86_64-unknown-linux-gnu | 16.2.0 | glibc 2.44 | pass |
| aarch64-unknown-linux-gnu | aarch64-unknown-linux-gnu | 16.2.0 | glibc 2.44 | pass |
| x86_64-pc-windows-gnu | x86_64-w64-mingw32 | 16.2.0 | MinGW-w64 14.0.0 | pass |

On the same machine, invoking the AArch64 lane with the x86_64 GNU compiler
failed the target guard as expected.
