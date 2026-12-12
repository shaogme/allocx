use kernel::TryClone;

impl<T: TryClone> Clone for T {
    fn clone(&self) -> Self {
        match self.try_clone() {
            Ok(value) => value,
            Err(_) => panic!("copy failed"),
        }
    }
}

fn main() {}
