use allocx_bench::HostSystem;
use allocx_core::Release;
use allocx_regex::{
    CompileError, CompileLimits, Limit, Mode, PrepareError, Regex, Scratch, SearchError,
    SearchInput, StorageStage, Work,
};
use allocx_testkit::{FaultInjectingAllocator, GrantRecorder, ModelAllocator, ModelConfig};
use std::{num::NonZeroUsize, thread};

#[test]
fn each_compile_request_fails_closed_and_returns_both_domains() {
    for stage in [StorageStage::Program, StorageStage::Temporary] {
        let mut boundary = None;
        for i in 1..80 {
            let p = GrantRecorder::<_, 64>::new(HostSystem);
            let t = GrantRecorder::<_, 64>::new(HostSystem);
            let pa = FaultInjectingAllocator::new(
                &p,
                (stage == StorageStage::Program).then(|| {
                    NonZeroUsize::new(i)
                        .expect("fixture must satisfy its documented resource and syntax limits")
                }),
            );
            let ta = FaultInjectingAllocator::new(
                &t,
                (stage == StorageStage::Temporary).then(|| {
                    NonZeroUsize::new(i)
                        .expect("fixture must satisfy its documented resource and syntax limits")
                }),
            );
            match Regex::try_compile_in(
                "(?P<words>[abc-é]+?)(z|x){1,3}",
                &pa,
                &ta,
                Default::default(),
            ) {
                Err(CompileError::Storage(s, _)) => assert_eq!(s, stage),
                Ok(re) => {
                    assert_eq!(
                        i,
                        1 + if stage == StorageStage::Program {
                            pa.requests_seen()
                        } else {
                            ta.requests_seen()
                        }
                    );
                    drop(re);
                    boundary = Some(i);
                }
                _ => panic!("failure must retain its storage stage"),
            }
            assert_eq!((p.live(), t.live()), (0, 0));
            assert_eq!((p.mismatches(), t.mismatches()), (0, 0));
            if boundary.is_some() {
                break;
            }
        }
        assert!(boundary.is_some_and(|n| n > 1));
    }
}

fn warm<A: Release>(domain: A) {
    let trace = GrantRecorder::<_, 64>::new(domain);
    let a = FaultInjectingAllocator::new(&trace, None);
    let re = Regex::try_compile_in("(?P<a>a+)(b)?", &a, &a, Default::default())
        .expect("fixture must satisfy its documented resource and syntax limits");
    let layout = re
        .scratch_layout(Mode::Captures)
        .expect("fixture must satisfy its documented resource and syntax limits");
    assert!(matches!(
        Scratch::try_new_in(layout, &a, layout.requested_bytes() - 1),
        Err(PrepareError::Limit)
    ));
    let failing = FaultInjectingAllocator::new(&a, NonZeroUsize::new(1));
    assert!(matches!(
        Scratch::try_new_in(layout, &failing, usize::MAX),
        Err(PrepareError::Storage(_))
    ));
    let mut s = Scratch::try_new_in(layout, &a, layout.requested_bytes())
        .expect("fixture must satisfy its documented resource and syntax limits");
    let requests = a.requests_seen();
    let renewals = trace.resizes();
    let initial = [Some(77..78), Some(9..99), Some(5..7), Some(80..85)];
    let mut out = initial.clone();
    for budget in 0..2000 {
        let result = re.try_captures_at(
            SearchInput::at("aa", 0),
            &mut s,
            &mut Work::new(budget),
            &mut out,
        );
        if result == Ok(true) {
            break;
        }
        assert_eq!(result, Err(SearchError::WorkLimit));
        assert_eq!(initial, out);
    }
    assert_eq!(out, [Some(0..2), Some(0..2), None, Some(80..85)]);
    assert_eq!(
        re.try_captures_at(
            SearchInput::at("a", 0),
            &mut s,
            &mut Work::new(usize::MAX),
            &mut out[..1]
        ),
        Err(SearchError::OutputTooSmall)
    );
    assert!(
        !re.try_captures_at(
            SearchInput::at("zzz", 0),
            &mut s,
            &mut Work::new(usize::MAX),
            &mut out
        )
        .expect("fixture must satisfy its documented resource and syntax limits")
    );
    assert_eq!(out, [None, None, None, Some(80..85)]);
    assert_eq!((a.requests_seen(), trace.resizes()), (requests, renewals));
    drop(s);
    drop(re);
    assert_eq!((trace.live(), trace.mismatches()), (0, 0));
}

#[test]
fn warm_calls_do_not_allocate_or_renew_in_two_domains() {
    warm(HostSystem);
    warm(
        ModelAllocator::new(ModelConfig {
            region_bytes: 32768,
            max_alignment: 64,
            max_metadata_records: 64,
        })
        .expect("fixture must satisfy its documented resource and syntax limits"),
    );
}

#[test]
fn oversized_scratch_does_not_add_work_and_failed_prepare_preserves_old() {
    let a = HostSystem;
    let small = Regex::try_compile_in("z", &a, &a, Default::default())
        .expect("fixture must satisfy its documented resource and syntax limits");
    let big = Regex::try_compile_in("(a|b){48}", &a, &a, Default::default())
        .expect("fixture must satisfy its documented resource and syntax limits");
    let make = |r: &Regex<'_, HostSystem>| {
        Scratch::try_new_in(
            r.scratch_layout(Mode::Captures)
                .expect("fixture must satisfy its documented resource and syntax limits"),
            &a,
            usize::MAX,
        )
        .expect("fixture must satisfy its documented resource and syntax limits")
    };
    let mut s = make(&small);
    let mut l = make(&big);
    let mut w = Work::new(usize::MAX);
    assert_eq!(
        big.try_find_at(SearchInput::at("", 0), &mut s, &mut w),
        Err(SearchError::ScratchTooSmall)
    );
    assert_eq!(w.remaining(), usize::MAX);
    let cost = |s: &mut Scratch<'_, HostSystem>, t: &str| {
        let mut w = Work::new(usize::MAX);
        assert_eq!(
            small
                .try_find_at(SearchInput::at(t, 0), s, &mut w)
                .expect("fixture must satisfy its documented resource and syntax limits"),
            None
        );
        usize::MAX - w.remaining()
    };
    let a = cost(&mut s, "aaaaaaaa");
    assert_eq!(a, cost(&mut l, "aaaaaaaa"));
    let twice = cost(&mut l, "aaaaaaaaaaaaaaaa");
    assert!(twice <= 2 * a && twice > a);
}

#[test]
fn work_and_temporary_limits_are_inclusive() {
    for kind in [Limit::CompileWork, Limit::TemporaryBytes] {
        let compile = |n| {
            Regex::try_compile_in(
                "(?P<n>[f-zi-lh]+){2,4}",
                &HostSystem,
                &HostSystem,
                CompileLimits::default().with(kind, n),
            )
        };
        let mut lo = 0;
        let mut hi = 16384;
        assert!(compile(hi).is_ok());
        while hi - lo > 1 {
            let mid = (hi + lo) / 2;
            if compile(mid).is_ok() {
                hi = mid
            } else {
                lo = mid
            }
        }
        assert!(matches!(compile(hi-1),Err(CompileError::Limit(c)) if c==kind));
        assert!(compile(hi).is_ok() && compile(hi + 1).is_ok());
    }
}

#[test]
fn explicit_stacks_bound_deep_nesting_and_counted_overflow() {
    let depth = if cfg!(miri) { 24 } else { 3000 };
    thread::Builder::new()
        .stack_size(96 * 1024)
        .spawn(move || {
            let pattern = format!("{}x{}", "(?:".repeat(depth), ")".repeat(depth));
            let options = CompileLimits::default().with(Limit::Depth, depth);
            let re = Regex::try_compile_in(&pattern, &HostSystem, &HostSystem, options)
                .expect("fixture must satisfy its documented resource and syntax limits");
            assert_eq!(re.stats().states(), 2);
            assert!(matches!(
                Regex::try_compile_in(
                    &pattern,
                    &HostSystem,
                    &HostSystem,
                    options.with(Limit::Depth, depth - 1)
                ),
                Err(CompileError::Limit(Limit::Depth))
            ));
            let p = format!("(xx){{{}}}", usize::MAX);
            assert!(matches!(
                Regex::try_compile_in(
                    &p,
                    &HostSystem,
                    &HostSystem,
                    options.with(Limit::Repeat, usize::MAX)
                ),
                Err(CompileError::Limit(Limit::States))
            ));
        })
        .expect("fixture must satisfy its documented resource and syntax limits")
        .join()
        .expect("fixture must satisfy its documented resource and syntax limits");
}

#[test]
fn capture_matrix_rejects_before_scanning_and_can_be_reprepared() {
    let re = Regex::try_compile_in(
        "((((((((a)))))))){16}",
        &HostSystem,
        &HostSystem,
        CompileLimits::default(),
    )
    .expect("valid counted group");
    let capture = re
        .scratch_layout(Mode::Captures)
        .expect("capture matrix fits usize");
    let ceiling = re
        .scratch_layout(Mode::Span)
        .expect("span layout")
        .requested_bytes();
    assert!(capture.requested_bytes() > ceiling);
    assert!(matches!(
        Scratch::try_new_in(capture, &HostSystem, ceiling),
        Err(PrepareError::Limit)
    ));
    let mut old = Scratch::try_new_in(
        re.scratch_layout(Mode::Span).expect("span layout"),
        &HostSystem,
        ceiling,
    )
    .expect("span fits");
    let sentinels = vec![Some(19..23); re.capture_count() + 1];
    let mut out = sentinels.clone();
    let mut w = Work::new(usize::MAX);
    let text = "a".repeat(16);
    assert_eq!(
        re.try_captures_at(SearchInput::at(&text, 0), &mut old, &mut w, &mut out),
        Err(SearchError::ScratchTooSmall)
    );
    assert_eq!(w.remaining(), usize::MAX);
    assert_eq!(out, sentinels);
    assert_eq!(
        re.try_find_at(SearchInput::at(&text, 0), &mut old, &mut w),
        Ok(Some(0..16))
    );
    let mut grown = Scratch::try_new_in(capture, &HostSystem, capture.requested_bytes() + 1)
        .expect("independent replacement");
    assert_eq!(
        re.try_captures_at(SearchInput::at("🙂", 2), &mut grown, &mut w, &mut out),
        Err(SearchError::InvalidStart)
    );
    assert_eq!(out, sentinels);
    assert_eq!(
        re.try_captures_at(SearchInput::at(&text, 0), &mut grown, &mut w, &mut out),
        Ok(true)
    );
    assert_eq!(out[1], Some(15..16));
    assert_eq!(out.last(), sentinels.last());
}
