#![no_implicit_prelude]
extern crate ax as renamed;
extern crate core as rust;
extern crate kernel;
#[cfg(feature = "vec")]
pub fn vec_check<A: kernel::Release + rust::default::Default>(a: A) {
    macro_rules! vec {
        () => {
            7
        };
    }
    let _: renamed::vec::Vec<u8, A> = renamed::try_vec![in a; vec!(), 4,].expect("fit");
    let _: renamed::vec::Vec<u8, A> = renamed::try_vec![9;1].expect("fit");
    #[cfg(feature = "panic-api")]
    {
        let _: renamed::vec::Vec<u8, A> = renamed::vec![vec!()];
    }
}
#[cfg(feature = "string")]
pub fn fmt_check<A: kernel::Release + rust::default::Default>(a: A) {
    macro_rules! format_args {
        () => {
            5
        };
    }
    let x = format_args!();
    let _: renamed::string::String<A> = renamed::try_format!(in a; "{x}").expect("fit");
    let _: renamed::string::String<A> = renamed::try_format!("x").expect("fit");
    #[cfg(feature = "panic-api")]
    {
        let _: renamed::string::String<A> = renamed::format!("{}", x);
    }
}
fn main() {}
