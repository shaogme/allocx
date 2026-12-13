use std::{env, process::Command};

fn main() {
    let out = env::var("OUT_DIR").expect("C compiler and OUT_DIR required") + "/stack.o";
    assert!(
        Command::new("cc")
            .args(["-O2", "-pthread", "-c", "stack.c", "-o", &out])
            .status()
            .expect("C compiler and OUT_DIR required")
            .success()
    );
    println!("cargo:rustc-link-arg={out}");
    println!("cargo:rerun-if-changed=stack.c");
}
