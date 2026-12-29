use allocx::{
    buddy::{Buddy, BuddyOptions, Geometry, Inline64K},
    buffer::BufferSource,
    core::{AllocError, Release, ReserveError},
    quota::{Quota, QuotaLimits},
    vec::Vec,
};
use std::{
    io::{self, Write},
    mem::MaybeUninit,
};

type Row = [u64; 3];

#[repr(align(65536))]
struct Region([MaybeUninit<u8>; 65536]);

pub(crate) struct Ingest;

#[derive(Default)]
struct Totals {
    batches: u64,
    rows: u64,
    checksum: u64,
}

impl Totals {
    fn commit<A: Release>(
        &mut self,
        rows: &Vec<Row, A>,
        refusal: &str,
        out: &mut impl Write,
    ) -> io::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        writeln!(
            out,
            "batch={} rows={} first={} last={} requested_bytes={} granted_bytes={} usable_capacity={} refusal={refusal}",
            self.batches + 1,
            rows.len(),
            rows[0][0],
            rows[rows.len() - 1][0],
            rows.requested_bytes(),
            rows.granted_bytes(),
            rows.usable_capacity()
        )?;
        for row in rows.iter() {
            let seq = self.rows;
            if row != &[seq, seq % 7, seq.wrapping_mul(17)] {
                return Err(io::Error::other("input continuity or payload mismatch"));
            }
            for &word in row {
                self.checksum = self.checksum.wrapping_mul(31).wrapping_add(word);
            }
            self.rows += 1;
        }
        self.batches += 1;
        Ok(())
    }
}

impl Ingest {
    pub(crate) fn demonstrate(n: u64, out: &mut impl Write) -> io::Result<()> {
        let mut region = Region([MaybeUninit::uninit(); 65536]);
        let geometry = Geometry::try_new(
            BuddyOptions {
                root_order: 16,
                min_order: 4,
            },
            1,
        )
        .map_err(io::Error::other)?;
        let buddy = Buddy::try_new_in(BufferSource::new(&mut region.0), geometry, Inline64K::new())
            .map_err(|e| io::Error::other(e.alloc_error()))?;
        let limits = QuotaLimits::new(3072, 1);
        let exact = Quota::new(&buddy, limits);
        let excess = Quota::with_access_limit(&buddy, limits, 4096);
        writeln!(out, "mode=exact")?;
        Self::run(&exact, n, out)?;
        writeln!(out, "mode=excess")?;
        Self::run(&excess, n, out)
    }

    fn run<A: Release, const E: usize>(
        quota: &Quota<A, E>,
        n: u64,
        out: &mut impl Write,
    ) -> io::Result<()> {
        let mut totals = Totals::default();
        let mut batch = Vec::try_with_capacity_in(128, quota).map_err(io::Error::other)?;
        for seq in 0..n {
            let row = [seq, seq % 7, seq.wrapping_mul(17)];
            if let Err(rejection) = batch.try_push(row) {
                if rejection.error() != ReserveError::Alloc(AllocError::quota_exceeded())
                    || batch.is_empty()
                {
                    return Err(io::Error::other(rejection.error()));
                }
                let pending = rejection.into_value();
                totals.commit(&batch, "request_limit", out)?;
                // The hard one-block limit forbids opening the next batch until the old ticket is returned.
                drop(batch);
                batch = Vec::try_with_capacity_in(128, quota).map_err(io::Error::other)?;
                batch
                    .try_push(pending)
                    .map_err(|e| io::Error::other(e.error()))?;
            }
        }
        totals.commit(&batch, "end", out)?;
        drop(batch);
        let stats = quota.stats();
        writeln!(
            out,
            "total_rows={} batches={} checksum={} live_requested_bytes={} live_accessible_bytes={} live_blocks={}",
            totals.rows,
            totals.batches,
            totals.checksum,
            stats.live_requested_bytes(),
            stats.live_accessible_bytes(),
            stats.live_blocks()
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::ingest::Ingest;
    use std::io::{self, Write};

    #[test]
    fn refused_output_is_not_a_successful_commit() {
        struct Reject;

        impl Write for Reject {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if bytes.starts_with(b"batch=") {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                Ok(bytes.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        assert_eq!(
            Ingest::demonstrate(171, &mut Reject)
                .expect_err("sink refused")
                .kind(),
            io::ErrorKind::BrokenPipe
        );
    }
}
