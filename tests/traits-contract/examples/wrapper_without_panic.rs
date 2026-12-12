use allocx_traits_contract::Local;
use ax::PanicClone;

fn requires_clone<T: Clone>() {}

fn main() {
    requires_clone::<PanicClone<Local>>();
}
