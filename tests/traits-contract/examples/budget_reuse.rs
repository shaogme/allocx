use kernel::{Reservation, Unmetered};
fn f(r: Reservation<Unmetered>) {
    let _ = r.commit_all();
    drop(r);
}
fn main() {}
