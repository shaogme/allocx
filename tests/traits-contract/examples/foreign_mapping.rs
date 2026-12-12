use ax::{cow::ToOwnedIn, string::String};
use kernel::Release;

impl<'a, A: Release> ToOwnedIn<&'a A> for str {
    type Owned = String<&'a A>;
}

fn main() {}
