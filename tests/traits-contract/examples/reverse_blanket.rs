use ax::rc::Rc;
use kernel::Release;

// In Core the trait is local. Model that exact coherence boundary in this crate.
trait LocalTryClone {}

impl<T: Clone> LocalTryClone for T {}

impl<T, A: Release> LocalTryClone for Rc<T, A> {}

fn main() {}
