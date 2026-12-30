use kernel::{Reservation, Unmetered};
fn cloneable<T: Clone>() {}
fn main() {
    cloneable::<Reservation<Unmetered>>();
}
