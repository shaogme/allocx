use kernel::Unmetered;
fn f(d: Unmetered, t: kernel::Terminal) {
    let _ = kernel::HoldDriver::finish(d, t);
}
fn main() {}
