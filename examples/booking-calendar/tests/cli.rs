use std::{path::Path, process::Command};

#[test]
fn fixture_and_invalid_edit_report_the_same_committed_calendar() {
    let expected = include_bytes!("../fixtures/expected.txt");
    for reject in [false, true] {
        let mut cli = Command::new(env!("CARGO_BIN_EXE_allocx-example-booking-calendar"));
        if reject {
            cli.arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/reject.txt"));
        }
        let out = cli.output().expect("launch calendar");
        assert_eq!(out.status.success(), !reject);
        assert_eq!(out.stdout, expected);
        if reject {
            assert!(
                String::from_utf8_lossy(&out.stderr)
                    .contains("InvalidBounds; returned Assign(35..35, 67)")
            );
        }
    }
}
