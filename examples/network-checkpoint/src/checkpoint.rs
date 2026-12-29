use crate::network::{Limits, Network};
use allocx::{
    arena::{Arena, Bump},
    buffer::BufferSource,
    core::AllocRequest,
};
use std::{
    alloc::Layout,
    ffi::OsString,
    fs::File,
    io::{self, Cursor, Read, Write},
    mem::MaybeUninit,
};

#[repr(align(64))]
struct Region([MaybeUninit<u8>; 32768]);

impl Region {
    fn arena(&mut self) -> io::Result<Arena<BufferSource<'_>, Bump>> {
        let layout = Layout::from_size_align(self.0.len(), 64).map_err(io::Error::other)?;
        let req = AllocRequest::try_new(layout).map_err(io::Error::other)?;
        Arena::try_new_in(BufferSource::new(&mut self.0), req, Bump)
            .map_err(|_| io::Error::other("region too small"))
    }
}

pub(crate) struct Checkpoint;

impl Checkpoint {
    pub(crate) fn run(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
        let mode = args.next();
        let path = args.next();
        if args.next().is_some() {
            return Err(io::Error::other("unexpected extra arguments"));
        }
        let mut source_store = Region([MaybeUninit::uninit(); 32768]);
        let mut candidate_store = Region([MaybeUninit::uninit(); 32768]);
        let mut scratch_store = Region([MaybeUninit::uninit(); 32768]);
        let (source, candidate) = (source_store.arena()?, candidate_store.arena()?);
        let scratch = scratch_store.arena()?;
        let mut online = Network::fixture(&source)?;
        let mut out = io::stdout().lock();
        let mut payload = [0; Limits::bytes() + 1];
        let bytes = match (mode.as_deref().and_then(|s| s.to_str()), path) {
            (Some("--export"), None) => {
                online.export(&scratch, &mut out)?;
                writeln!(out)?;
                return out.flush();
            }
            (Some("--restore" | "--normalize"), Some(path)) => {
                let mut file = File::open(path)?;
                // The extra byte distinguishes at-limit input from an oversized file.
                let mut used = 0;
                while used < payload.len() {
                    match file.read(&mut payload[used..]) {
                        Ok(0) => break,
                        Ok(n) => used += n,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e),
                    }
                }
                &payload[..used]
            }
            (None, None) if mode.is_none() => {
                let mut cursor = Cursor::new(&mut payload[..Limits::bytes()]);
                online.export(&scratch, &mut cursor)?;
                let used = cursor.position() as usize;
                &payload[..used]
            }
            _ => {
                return Err(io::Error::other(
                    "usage: network-checkpoint [--export | --restore FILE | --normalize FILE]",
                ));
            }
        };
        if mode.as_deref().and_then(|s| s.to_str()) == Some("--normalize") {
            online.restore(bytes, &candidate, &scratch)?;
            online.export(&scratch, &mut out)?;
            writeln!(out)?;
            return out.flush();
        }
        writeln!(out, "before {}", online.impact(&scratch)?)?;
        match online.restore(bytes, &candidate, &scratch) {
            Ok(()) => writeln!(out, "published {}", online.impact(&scratch)?)?,
            Err(e) => {
                writeln!(out, "unchanged {}", online.impact(&scratch)?)?;
                out.flush()?;
                return Err(e);
            }
        }
        out.flush()
    }
}

#[test]
fn byte_limit_is_inclusive_and_failed_candidates_do_not_change_online_edges() {
    let mut source_store = Region([MaybeUninit::uninit(); 32768]);
    let mut scratch_store = Region([MaybeUninit::uninit(); 32768]);
    let mut candidate_store = Region([MaybeUninit::uninit(); 32768]);
    let source = source_store.arena().expect("online region");
    let candidate = candidate_store.arena().expect("candidate region");
    let scratch = scratch_store.arena().expect("scratch region");
    let mut online = Network::fixture(&source).expect("fixture");
    let mut saved = Vec::new();
    online
        .export(&scratch, &mut saved)
        .expect("capture online topology");
    let mut body = vec![b' '; Limits::bytes() + 1];
    body[..saved.len()].copy_from_slice(&saved);
    for bad in [
        body.as_slice(),
        include_bytes!("../fixtures/trailing.json").as_slice(),
        include_bytes!("../fixtures/duplicate.json").as_slice(),
    ] {
        assert!(online.restore(bad, &candidate, &scratch).is_err());
        let mut unchanged = Vec::new();
        online
            .export(&scratch, &mut unchanged)
            .expect("original still online");
        assert_eq!(unchanged, saved);
    }
    online
        .restore(&body[..Limits::bytes()], &candidate, &scratch)
        .expect("inclusive wire limit");
}
