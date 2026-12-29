use kernel::{AllocatorAware, NewIn, Release, TryDefaultIn};

struct Local<A>(A);

impl<A: Release> AllocatorAware for Local<A> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        &self.0
    }
}

impl<A: Release> NewIn for Local<A> {
    fn new_in(a: A) -> Self {
        Self(a)
    }
}

impl<A: Release> TryDefaultIn for Local<A> {
    type DefaultAllocator = A;
    type Error = ();

    fn try_default_in(a: A) -> Result<Self, ()> {
        Ok(Self(a))
    }
}

fn main() {}
