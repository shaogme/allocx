use std::{
    ffi::OsString,
    io::{Error, Result},
};

use allocx_bench::BenchConfig;

#[cfg(feature = "host-allocator")]
use {
    allocx_bench::HostSystem,
    allocx_core::{AllocRequest, Allocate, Release},
    std::alloc::Layout,
};

#[test]
fn identity_and_invalid_inputs() -> Result<()> {
    let args = ["identity", "--seed", "1"].into_iter().map(OsString::from);
    let invalid = ["identity", "--seeds", "1,1"]
        .into_iter()
        .map(OsString::from);
    let identity = ["identity"].into_iter().map(OsString::from);
    let parsed = BenchConfig::parse(identity)?.ok_or_else(|| Error::other("missing identity"))?;
    if parsed.inputs().stage.name() == "identity"
        && BenchConfig::parse(args).is_err()
        && BenchConfig::parse(invalid).is_err()
    {
        Ok(())
    } else {
        Err(Error::other(
            "invalid input was accepted or identity was lost",
        ))
    }
}

#[cfg(feature = "host-allocator")]
#[test]
fn host_allocates_and_releases_the_same_layout() -> Result<()> {
    let layout = Layout::from_size_align(64, 64).map_err(Error::other)?;
    let request =
        AllocRequest::try_new(layout).map_err(|error| Error::other(format!("{error:?}")))?;
    let ptr = HostSystem
        .try_allocate(request.exact())
        .map_err(|error| Error::other(format!("{error:?}")))?;
    let aligned = ptr.pointer().as_ptr().addr().is_multiple_of(64);
    // SAFETY: The test owns this live pointer and passes the exact original request.
    unsafe { HostSystem.release(ptr) };
    if aligned {
        Ok(())
    } else {
        Err(Error::other("unexpected hosted allocation layout"))
    }
}
