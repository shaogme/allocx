use std::process::Command;

fn run(n: &str) -> String {
    let r = Command::new(env!("CARGO_BIN_EXE_allocx-example-bounded-ingest"))
        .args(["--rows", n])
        .output()
        .expect("start ingest");
    assert!(r.status.success(), "{:?}", r.stderr);
    String::from_utf8(r.stdout).expect("UTF-8")
}

#[test]
fn rollovers_replay_the_refused_row_and_retire_each_domain() {
    let output = run("171");
    let checksum = (0..171u64)
        .flat_map(|n| [n, n % 7, n * 17])
        .fold(0u64, |c, n| c.wrapping_mul(31).wrapping_add(n));
    assert_eq!(
        output.lines().collect::<Vec<_>>(),
        [
            "mode=exact",
            "batch=1 rows=128 first=0 last=127 requested_bytes=3072 granted_bytes=3072 usable_capacity=128 refusal=request_limit",
            "batch=2 rows=43 first=128 last=170 requested_bytes=3072 granted_bytes=3072 usable_capacity=128 refusal=end",
            &format!(
                "total_rows=171 batches=2 checksum={checksum} live_requested_bytes=0 live_accessible_bytes=0 live_blocks=0"
            ),
            "mode=excess",
            "batch=1 rows=170 first=0 last=169 requested_bytes=3072 granted_bytes=4096 usable_capacity=170 refusal=request_limit",
            "batch=2 rows=1 first=170 last=170 requested_bytes=3072 granted_bytes=4096 usable_capacity=170 refusal=end",
            &format!(
                "total_rows=171 batches=2 checksum={checksum} live_requested_bytes=0 live_accessible_bytes=0 live_blocks=0"
            ),
        ]
    );
}

#[test]
fn empty_input_does_not_emit_a_batch_and_invalid_arguments_fail() {
    assert!(!run("0").lines().any(|line| line.starts_with("batch=")));
    for bad in ["-1", "x"] {
        let output = Command::new(env!("CARGO_BIN_EXE_allocx-example-bounded-ingest"))
            .args(["--rows", bad])
            .output()
            .expect("start ingest");
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    }
}
