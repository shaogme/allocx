use serde_json::{Value, from_slice};

use std::{
    path::Path,
    process::{Command, Output},
};

type Topology = (Vec<u64>, Vec<([u64; 2], u64)>);

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_allocx-example-network-checkpoint"))
        .args(args)
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")))
        .output()
        .expect("start network-checkpoint")
}

fn business_topology(bytes: &[u8]) -> Topology {
    let wire: Value = from_slice(bytes).expect("JSON snapshot");
    assert_eq!(wire[0], 1);
    assert_eq!(wire[1], true);
    let ids: Vec<_> = wire[2]
        .as_array()
        .expect("nodes")
        .iter()
        .map(|n| n.as_u64().expect("service ID"))
        .collect();
    let mut links: Vec<_> = wire[3]
        .as_array()
        .expect("links")
        .iter()
        .map(|edge| {
            let index = |i: usize| -> usize {
                usize::try_from(edge[i].as_u64().expect("local index")).expect("fits word")
            };
            (
                [ids[index(0)], ids[index(1)]],
                edge[2].as_u64().expect("weight"),
            )
        })
        .collect();
    let mut nodes = ids;
    nodes.sort_unstable();
    links.sort_unstable();
    (nodes, links)
}

#[test]
fn default_export_and_round_trip_preserve_the_logical_multigraph() {
    let original = run(&["--export"]);
    assert!(original.status.success());
    let expected = (
        vec![10, 20, 30, 40],
        vec![([10, 20], 1), ([10, 20], 2), ([20, 10], 3), ([20, 30], 4)],
    );
    assert_eq!(business_topology(&original.stdout), expected);
    let reordered = run(&["--normalize", "fixtures/reordered.json"]);
    assert!(reordered.status.success(), "{:?}", reordered.stderr);
    assert_eq!(business_topology(&reordered.stdout), expected);
    let round_trip = run(&[]);
    assert!(round_trip.status.success());
    assert_eq!(
        String::from_utf8(round_trip.stdout).expect("UTF-8"),
        "before nodes=4 links=4 from=10 reachable=[10, 20, 30]\npublished nodes=4 links=4 from=10 reachable=[10, 20, 30]\n"
    );
    let changed = run(&["--restore", "fixtures/alternate.json"]);
    assert!(changed.status.success());
    assert!(
        String::from_utf8(changed.stdout)
            .expect("UTF-8")
            .contains("published nodes=4 links=2 from=10 reachable=[10, 40]")
    );
}

#[test]
fn restore_rejects_invalid_candidates_and_the_live_graph_remains_queryable() {
    for file in [
        "bad-endpoint",
        "duplicate",
        "too-many-edges",
        "too-many-nodes",
        "trailing",
        "wrong-direction",
        "missing-entry",
    ] {
        let path = format!("fixtures/{file}.json");
        let bad = run(&["--restore", &path]);
        assert!(!bad.status.success(), "{file}");
        assert_eq!(
            String::from_utf8(bad.stdout).expect("UTF-8"),
            "before nodes=4 links=4 from=10 reachable=[10, 20, 30]\nunchanged nodes=4 links=4 from=10 reachable=[10, 20, 30]\n",
            "{file}"
        );
        assert!(!bad.stderr.is_empty(), "{file}");
    }
}
