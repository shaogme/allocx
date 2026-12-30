//! Link both report rendering and a real adapter failure without a global allocator.
use allocx::core::{
    ReserveError,
    panic_report::{PanicCause, PanicReport, Site},
};
use core::{
    fmt::{self, Write},
    hint::black_box,
    panic::PanicInfo,
};

struct Buffer {
    bytes: [u8; 192],
    used: usize,
}

impl Buffer {
    fn new() -> Self {
        Self {
            bytes: [0; 192],
            used: 0,
        }
    }
}

impl Write for Buffer {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.used.checked_add(text.len()).ok_or(fmt::Error)?;
        let chunk = self.bytes.get_mut(self.used..end).ok_or(fmt::Error)?;
        chunk.copy_from_slice(text.as_bytes());
        self.used = end;
        Ok(())
    }
}

#[inline(never)]
pub fn exercise() -> bool {
    let site = const { Site::new("NoAlloc::reserve") };
    let cause = PanicCause::reserve(ReserveError::CapacityOverflow);
    let mut out = Buffer::new();
    let complete = write!(out, "{}", PanicReport::new(site, cause)).is_ok();
    let result = if black_box(false) {
        Err(ReserveError::CapacityOverflow)
    } else {
        Ok(())
    };
    PanicReport::or_raise(result, site);
    complete && black_box(&out.bytes[..out.used]).ends_with(b"capacity-overflow")
}

#[inline(never)]
pub fn record(info: &PanicInfo<'_>) {
    let mut out = Buffer::new();
    let _ = write!(out, "{}", info.message());
    black_box(&out.bytes[..out.used]);
}
