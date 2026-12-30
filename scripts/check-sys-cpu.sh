#!/bin/sh
# Opt-in, native x86-64 Linux/glibc 2.33+ gate; not a portable build requirement.
# Needs Rust GNU + musl targets, Python 3, readelf and GNU objdump with Rust demangling.
# Default: build/link, inspect imports/assembly and exercise only unavailable providers.
# --qualified-host CPU also executes the explicit probes pinned to CPU. Use ONLY on a
# trusted host whose arch_prctl can return faithfully (no seccomp trap/kill/spoof),
# CPUID is permitted without revocation, and CPU/OS state remains valid throughout.
# Set KEEP_SYS_CPU_PROOFS=1 to keep the binaries, symbol tables and disassembly.
set -eu

cpu=
case "$#:${1:-}" in
    0:) ;;
    2:--qualified-host)
        cpu=$2
        case "$cpu" in ''|*[!0-9]*) echo "expected a numeric CPU" >&2; exit 2 ;; esac
        ;;
    *) echo "usage: $0 [--qualified-host CPU]" >&2; exit 2 ;;
esac
case "$(uname -s):$(uname -m):$(rustc -vV | sed -n 's/^host: //p')" in
    Linux:x86_64:x86_64-unknown-linux-gnu) ;;
    *) echo "requires native x86_64-unknown-linux-gnu" >&2; exit 2 ;;
esac
getconf GNU_LIBC_VERSION
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
tmp=$(mktemp -d "${TMPDIR:-/tmp}/allocx-sys-cpu.XXXXXXXX")
if [ "${KEEP_SYS_CPU_PROOFS:-0}" = 1 ]; then
    echo "proof directory: $tmp"
else
    trap 'rm -rf -- "$tmp"' EXIT
fi
mkdir "$tmp/src"
cd "$tmp"
python3 - "$root" <<'PY'
import json
from pathlib import Path
import sys
path = json.dumps(str(Path(sys.argv[1], "crates/allocx-simd")))
Path("Cargo.toml").write_text(f"""[package]
name = "cpu-proof"
version = "0.0.0"
edition = "2024"
[workspace]
[dependencies]
allocx-simd = {{ path = {path}, default-features = false }}
[features]
runtime = ["allocx-simd/runtime-dispatch"]
[profile.release]
lto = true
codegen-units = 1
""")
PY
cat > src/main.rs <<'RS'
use allocx_simd::{Engine, HostProbe, InitError, InitSource, InitStatus};
fn main() {
    let (provider, expected) = match std::env::args().nth(1).as_deref() {
        Some("absent") => (HostProbe::GlibcSnapshot, None),
        Some("glibc") => (HostProbe::GlibcSnapshot, Some(InitSource::GlibcSnapshot)),
        Some("musl") => (HostProbe::LocalCpuid, Some(InitSource::MuslCpuid)),
        Some("gnu") => (HostProbe::LocalCpuid, Some(InitSource::LocalCpuid)),
        _ => panic!("unknown check"),
    };
    // With "absent", the provider must be compiled out. All other modes
    // require the invoking host's explicit CPU/syscall/lifetime contract.
    match unsafe { Engine::initialize_on_qualified_host(provider) } {
        Ok(engine) => {
            assert_eq!(Engine::initialization_status(), InitStatus::Ready(expected.unwrap()));
            assert_eq!(engine.find_byte(&[7; 128], 7), Some(0));
        }
        Err(InitError::Unavailable) => assert!(expected.is_none()),
        _ => panic!("unexpected provider outcome"),
    }
}
RS
cat > cfg-one <<'SH'
#!/bin/sh
rustc=$1; shift
case " $* " in
    *" --crate-name $ONLY_CFG "*) exec "$rustc" "$@" --cfg allocx_glibc_2_33 ;;
esac
exec "$rustc" "$@"
SH
chmod +x cfg-one
unset CARGO_ENCODED_RUSTFLAGS RUSTC_WORKSPACE_WRAPPER
for lane in build-only generic simd-only-cfg sys-only-cfg both-cfg musl; do
    unset RUSTC_WRAPPER ONLY_CFG
    export CARGO_TARGET_DIR="$tmp/$lane" RUSTFLAGS=''
    set -- --features runtime
    target=x86_64-unknown-linux-gnu
    case "$lane" in
        build-only) set -- ;;
        simd-only-cfg) export ONLY_CFG=allocx_simd RUSTC_WRAPPER="$tmp/cfg-one" ;;
        sys-only-cfg) export ONLY_CFG=allocx_sys RUSTC_WRAPPER="$tmp/cfg-one" ;;
        both-cfg) export RUSTFLAGS='--cfg allocx_glibc_2_33' ;;
        musl) target=x86_64-unknown-linux-musl ;;
    esac
    cargo build --offline --release --target "$target" "$@"
    exe="$CARGO_TARGET_DIR/$target/release/cpu-proof"
    graph="$CARGO_TARGET_DIR/features"
    cargo tree --offline --locked --target "$target" --prefix none -e normal,features "$@" > "$graph"
    if [ "$lane" = build-only ]; then
        if grep '^allocx-sys ' "$graph"; then echo "unexpected sys dependency" >&2; exit 1; fi
    else
        test "$(grep '^allocx-sys feature ' "$graph")" = 'allocx-sys feature "cpu"'
    fi
    table="$CARGO_TARGET_DIR/symbols"
    readelf -Ws --wide "$exe" > "$table"
    if [ "$lane" = both-cfg ]; then
        grep -Eq 'UND .*__x86_get_cpuid_feature_leaf@GLIBC_2\.33' "$table"
        if [ -n "$cpu" ]; then taskset -c "$cpu" "$exe" glibc; fi
    else
        if grep -E 'UND .*__x86_get_cpuid_feature_leaf' "$table"; then exit 1; fi
        "$exe" absent
        if [ -n "$cpu" ]; then
            case "$lane" in
                generic) taskset -c "$cpu" "$exe" gnu ;;
                musl) taskset -c "$cpu" "$exe" musl ;;
            esac
        fi
    fi
    printf '%s: passed\n' "$lane"
done

# These are valid rustc target specifications; resolving their *normal* graph
# does not require the corresponding target's prebuilt std. Verify the same
# target boundary without relying on dev-dependency feature unification.
unset RUSTC_WRAPPER ONLY_CFG RUSTFLAGS
for target in \
    x86_64-pc-windows-msvc x86_64-pc-windows-gnu \
    x86_64-unknown-linux-gnu x86_64-unknown-linux-musl x86_64-oe-linux-gnu; do
    cargo tree --offline --locked --target "$target" --prefix none -e normal,features --features runtime > "$tmp/graph-$target"
    test "$(grep '^allocx-sys feature ' "$tmp/graph-$target")" = 'allocx-sys feature "cpu"'
done
for target in \
    x86_64-uwp-windows-msvc x86_64-uwp-windows-gnu \
    x86_64-pc-windows-gnullvm x86_64-win7-windows-msvc x86_64-win7-windows-gnu \
    x86_64-unknown-linux-gnux32 x86_64-unikraft-linux-musl \
    x86_64-linux-android \
    aarch64-unknown-linux-gnu i686-unknown-linux-gnu thumbv6m-none-eabi; do
    cargo tree --offline --locked --target "$target" --prefix none -e normal,features --features runtime > "$tmp/graph-$target"
    if grep '^allocx-sys ' "$tmp/graph-$target"; then
        echo "runtime sys dependency leaked to $target" >&2
        exit 1
    fi
done
printf '%s\n' 'runtime provider graph: four reviewed target triples plus the identical-cfg OE alias; eleven excluded targets'

# Fail closed on a new optimizer shape: review its control flow instead of
# calling "cpuid somewhere after a syscall in the file" an ordering proof.
objdump -C -d --no-show-raw-insn "$exe" > "$tmp/musl.asm"
python3 - "$tmp/musl.asm" <<'PY'
from pathlib import Path
import re
import sys
asm = Path(sys.argv[1]).read_text()
blocks = re.split(r"^[\da-f]+ <(.*)>:\n", asm, flags=re.M)
functions = dict(zip(blocks[1::2], blocks[2::2]))
def provider(name):
    selected = [body for symbol, body in functions.items()
                if "allocx_simd::detect::platform::Provider" in symbol and symbol.endswith("::" + name)]
    if len(selected) != 1:
        raise SystemExit(f"expected one {name} function; review disassembly")
    return selected[0]
guard = provider("musl")
entry = guard.split("syscall", 1)
if len(entry) != 2 or "$0x1011,%edi" not in entry[0] or "$0x9e,%eax" not in entry[0]:
    raise SystemExit("ARCH_GET_CPUID syscall not found")
if re.search(r"\b(?:cpuid|xgetbv)\b", guard):
    raise SystemExit("speculative local CPU instruction in guard")
# On mismatch jne skips the call. On match execution falls through to it.
flow = re.search(r"cmp\s+\$0x1,%\w+\n\s*[\da-f]+:\s+jne\s+([\da-f]+)[^\n]*\n"
                 r"(?:\s*[\da-f]+:\s+push[^\n]*\n)?\s*([\da-f]+):\s+callq?\s+[^\n]*::local>", entry[1])
if not flow or int(flow[1], 16) <= int(flow[2], 16):
    raise SystemExit("could not prove that exactly 1 reaches the local reader")
local = provider("local")
if not re.search(r"\bcpuid\b", local) or "xgetbv" not in local:
    raise SystemExit("did not inspect the actual local CPUID/XCR0 reader")
print("release LTO: exact permission branch dominates local reader")
PY
