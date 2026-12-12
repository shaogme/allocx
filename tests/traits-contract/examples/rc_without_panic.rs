use ax::rc::Rc;
use kernel::Release;

fn requires_clone<T: Clone>() {}

fn check<A: Release>() {
    requires_clone::<Rc<(), A>>();
}

fn main() {}
