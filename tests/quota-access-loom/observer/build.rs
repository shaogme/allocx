fn main() {
    // Cargo does not propagate cfg(test) to dependencies of unit tests.
    // Select Observe's existing Loom atomics as a *linked dependency* of the
    // actual Quota models. No production package depends on this workspace.
    println!("cargo:rustc-cfg=test");
    println!("cargo:rerun-if-changed=build.rs");
}
