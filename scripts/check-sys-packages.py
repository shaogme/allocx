#!/usr/bin/env python3
"""Build a new offline Linux application using only Cargo's staged .crate registry."""
import json
import os
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
PACKAGES = ["core", "source", "sys", "vm", "numa", "lock", "tls", "simd"]


def main():
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=ROOT))
    with tempfile.TemporaryDirectory(prefix="allocx-sys-package-") as directory:
        root = Path(directory)
        patches = root / "build-patches.toml"
        patches.write_text("[patch.crates-io]\n" + "".join(
            f'{p["name"]} = {{path={json.dumps(str(Path(p["manifest_path"]).parent))}}}\n'
            for p in metadata["packages"]))
        output = root / "target"
        command = ["cargo", "package", "--locked", "--offline", "--target-dir", str(output),
                   "--config", str(patches)]
        for package in PACKAGES:
            command.extend(["-p", "allocx-" + package])
        subprocess.run(command, cwd=ROOT, check=True)
        # Cargo staged these exact checksummed archives/indices for multi-package
        # verification. The new application intentionally gets no source path patches.
        registry = output / "package" / "tmp-registry"
        for name in PACKAGES:
            if not any(registry.glob(f"allocx-{name}-*.crate")):
                raise ValueError(f"missing staged archive for {name}")
        probe = root / "consumer"
        (probe / "src").mkdir(parents=True)
        (probe / ".cargo").mkdir()
        (probe / ".cargo/config.toml").write_text(
            '[source.crates-io]\nreplace-with = "staged"\n[source.staged]\n'
            f'local-registry = {json.dumps(str(registry))}\n')
        deps = []
        for package in metadata["packages"]:
            name = package["name"]
            if name.removeprefix("allocx-") in PACKAGES:
                features = {"allocx-simd": ["runtime-dispatch"],
                            "allocx-sys": ["vm", "numa"]}.get(name, [])
                deps.append(f'{name} = {{version="={package["version"]}", features={json.dumps(features)}}}')
        (probe / "Cargo.toml").write_text(
            '[package]\nname="sys-archive-probe"\nversion="0.1.0"\nedition="2024"\n'
            '[workspace]\n[dependencies]\n' + '\n'.join(deps) + '\n')
        (probe / "src/main.rs").write_text("""
struct Binding(u8);
impl allocx_tls::StaticBinding for Binding {
    fn on_exit(&'static self) {}
}
static KEY: allocx_tls::StaticBindingKey<Binding> = allocx_tls::StaticBindingKey::new();
static VALUE: Binding = Binding(7);
fn main() {
    KEY.bind(&VALUE).expect("publish TLS");
    assert_eq!(KEY.current().expect("query TLS").map(|v| v.0), Some(7));
    KEY.begin_detach(&VALUE).expect("detach TLS");
    KEY.end_detach().expect("retire TLS");
    let page = allocx_sys::vm::RawReservation::page_size().expect("native page size");
    let ticket = allocx_sys::vm::RawReservation::reserve(page).expect("reserve");
    // SAFETY: sole unmoved receipt, no overlapping lease or further access.
    unsafe { ticket.release().expect("release") };
    assert_eq!(allocx_numa::NodeSet::max_node_mask_bits(), 4096);
    let _ = allocx_simd::Engine::current();
    let _ = allocx_lock::RawMutex::new();
}
""")
        env = dict(os.environ, CARGO_HOME=str(root / "empty-cargo-home"),
                   CARGO_TARGET_DIR=str(root / "consumer-target"))
        subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=probe, env=env, check=True)
        subprocess.run(["cargo", "run", "--release", "--locked", "--offline"], cwd=probe, env=env, check=True)


if __name__ == "__main__":
    main()
