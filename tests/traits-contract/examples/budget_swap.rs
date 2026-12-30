use kernel::{Reservation, Unmetered};
fn f(a: Reservation<Unmetered>, b: Reservation<Unmetered>) {
    let _ = a.driver.finish(b.driver);
}
fn main() {}
