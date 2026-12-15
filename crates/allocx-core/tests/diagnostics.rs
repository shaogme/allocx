#![cfg(feature = "inspect-ext")]
use Reading::*;
use Window::Node;
use allocx_core::{Inspect, InspectNodeIndex, InspectOutput, MemoryStats, diagnostics::*};
allocx_core::diagnostic_metrics! {"test";
    BINS:"bins",Bucket,Events,Bin,Current;
    SIZES:"sizes",Gauge,Bytes,Scalar,Current;
}
struct Source;
impl Inspect for Source {
    fn inspect(&self, out: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let Some(n) = out.push_node("test::Source", None, parent, MemoryStats::default()) else {
            return;
        };
        out.push_counter(n, "test::size", 3, false);
        if let Some(b) = out.prepare(n, &BINS, 2, Cost::Scan(4)) {
            assert!(b.write(
                &[(Some(0), Exact(0)), (Some(1), Saturated)],
                Node,
                Coverage::Whole
            ));
        }
        out.record(
            n,
            &SIZES,
            Estimate {
                value: 42,
                method: "fixture",
            },
            Window::Independent,
        );
    }
}
#[test]
fn capacities_dyn_dispatch_and_multi_root_budget_are_independent() {
    let defs = [BINS, SIZES];
    for nodes in 0..=2 {
        for counters in 0..=2 {
            for size in 0..=6 {
                let mut a = [None; 2];
                let mut b = [None; 2];
                let mut c = [None; 6];
                let mut o = InspectOutput::with_diagnostics(
                    &mut a[..nodes],
                    &mut b[..counters],
                    &mut c[..size],
                    DiagnosticRequest::selected(&defs).with_scan_budget(4),
                )
                .expect("valid");
                let src: &dyn Inspect = &Source;
                o.capture(src);
                let old = o.capture(src);
                assert_eq!(old.nodes_written(), nodes);
                assert_eq!(old.counters_written(), nodes.min(counters));
                assert_eq!(old.nodes_truncated(), nodes < 2);
                assert_eq!(old.counters_truncated(), counters < nodes);
                let report = o.diagnostic_report().expect("enabled");
                assert!(
                    o.diagnostics()
                        .iter()
                        .flatten()
                        .all(|d| d.node.as_usize() < nodes)
                );
                let full = o
                    .diagnostics()
                    .iter()
                    .flatten()
                    .filter(|d| d.index.is_some())
                    .count();
                assert_eq!(full, if nodes > 0 && size >= 2 { 2 } else { 0 });
                assert_eq!(report.scan_used, full * 2);
                assert_eq!(report.any_saturated, full == 2);
                assert_eq!(report.scan_denied, usize::from(nodes == 2 && size >= 4));
                if size >= 5 && nodes == 2 {
                    assert_eq!(report.written, 5);
                    assert!(!report.truncated);
                }
            }
        }
    }
}
#[test]
fn malformed_selection_bad_parent_and_uncommitted_batch_never_publish() {
    let mut nodes = [None; 2];
    let mut detail = [None; 4];
    assert!(matches!(
        InspectOutput::with_diagnostics(
            &mut nodes,
            &mut [],
            &mut detail,
            DiagnosticRequest::selected(&[BINS; 33])
        ),
        Err(DiagnosticError::TooMany)
    ));
    assert!(matches!(
        InspectOutput::with_diagnostics(
            &mut nodes,
            &mut [],
            &mut detail,
            DiagnosticRequest::selected(&[SIZES; 2])
        ),
        Err(DiagnosticError::Duplicate)
    ));
    let mut other = [None; 1];
    let n = InspectOutput::new(&mut other, &mut [])
        .expect("empty")
        .push_node("source", None, None, MemoryStats::default())
        .expect("n");
    {
        let mut o = InspectOutput::with_diagnostics(
            &mut nodes,
            &mut [],
            &mut detail,
            DiagnosticRequest::cheap(),
        )
        .expect("valid");
        assert!(o.prepare(n, &BINS, 2, Cost::Cheap).is_none());
        assert!(
            o.push_node("bad", None, Some(n), MemoryStats::default())
                .is_none()
        );
        let node = o
            .push_node("test", None, None, MemoryStats::default())
            .expect("n");
        let _abandoned = o.prepare(node, &BINS, 2, Cost::Cheap).expect("batch");
        assert!(
            !o.prepare(node, &BINS, 2, Cost::Cheap)
                .expect("batch")
                .write(
                    &[(Some(1), Exact(2)), (Some(1), Exact(3))],
                    Node,
                    Coverage::Whole
                )
        );
        assert!(
            !o.prepare(node, &SIZES, 1, Cost::Cheap)
                .expect("batch")
                .scalar(Bounds { low: 4, high: 3 }, Node)
        );
        o.record(node, &SIZES, Exact(usize::MAX), Node);
        assert!(o.diagnostic_report().expect("diagnostics").truncated);
        assert!(!o.diagnostic_report().expect("diagnostics").any_saturated);
        assert_eq!(o.diagnostics().len(), 1);
    }
    assert!(matches!(
        InspectOutput::with_diagnostics(&mut [], &mut [], &mut detail, DiagnosticRequest::cheap()),
        Err(DiagnosticError::BufferNotEmpty)
    ));
}
#[test]
fn lock_scope_nested_denial_and_unwind_restores_the_budget() {
    let mut nodes = [None; 2];
    let mut detail = [None; 4];
    let defs = [BINS];
    let mut o = InspectOutput::with_diagnostics(
        &mut nodes,
        &mut [],
        &mut detail,
        DiagnosticRequest::selected(&defs).with_scan_budget(4),
    )
    .expect("empty");
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        o.fast_only().fast_only().capture(&Source);
        panic!("unlock");
    }));
    assert!(res.is_err());
    o.capture(&Source);
    assert_eq!(
        o.diagnostics()[0].expect("denied").value,
        Unavailable(Reason::ScanDenied)
    );
    assert_eq!(o.diagnostic_report().expect("report").scan_used, 4);
    assert_eq!(o.diagnostics().len(), 3);
}
#[cfg(target_has_atomic = "ptr")]
#[test]
fn exact_max_and_sticky_overflow_are_different() {
    let a = AtomicEvent::empty();
    a.add(usize::MAX - 1);
    a.add(1);
    assert_eq!(a.read(), Exact(usize::MAX));
    a.add(1);
    assert_eq!(a.read(), Saturated);
    #[cfg(feature = "diagnostic-events")]
    {
        let mut c = allocx_core::EventCount::ZERO;
        c.add(usize::MAX);
        assert_eq!(Reading::from(c), Exact(usize::MAX));
        c.add(2);
        assert_eq!(Reading::from(c), Saturated);
    }
}

#[test]
fn dense_counts_guard_the_absolute_index_and_whole_sample() {
    let mut a = [None];
    let mut c = [None; 2];
    let mut o =
        InspectOutput::with_diagnostics(&mut a, &mut [], &mut c, DiagnosticRequest::cheap())
            .expect("out");
    let n = o
        .push_node("test::D", None, None, MemoryStats::default())
        .expect("node");
    assert!(!o.prepare(n, &BINS, 2, Cost::Cheap).expect("pair").counts(
        usize::MAX,
        &[1, 2],
        Node,
        Coverage::Whole
    ));
    assert!(!o.prepare(n, &BINS, 2, Cost::Cheap).expect("pair").counts(
        0,
        &[1, 2],
        Node,
        Coverage::Sample {
            taken: 4,
            eligible: Some(3),
            method: "all"
        }
    ));
    assert!(o.diagnostics().is_empty());
    assert!(o.prepare(n, &BINS, 2, Cost::Cheap).expect("pair").counts(
        usize::MAX - 1,
        &[0, 3],
        Node,
        Coverage::Whole
    ));
    assert_eq!(o.diagnostics()[1].expect("last").index, Some(usize::MAX));
    assert!(!o.wants_any(&[&BINS]));
    assert!(o.diagnostic_report().expect("report").truncated);
}
