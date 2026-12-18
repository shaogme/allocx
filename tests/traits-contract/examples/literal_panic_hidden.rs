use kernel::Release;
#[cfg(feature = "vec")]
fn vec_hidden<A: Release>(a: A) {
    let _ = ax::vec![in a; 1u8];
}
#[cfg(feature = "string")]
fn format_hidden<A: Release>(a: A) {
    let _ = ax::format!(in a; "test");
}
fn main() {}
