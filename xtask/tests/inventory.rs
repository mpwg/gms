// SPDX-License-Identifier: AGPL-3.0-or-later

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::process::Command;

// #32 T1. https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json
// The independent counts per owner come from https://github.com/mpwg/gms/issues/2.
#[test]
#[ignore = "requires target/reference/jellyfin-12.4.json"]
fn published_jellyfin_12_4_inventory() {
    let output = Command::new(env!("CARGO_BIN_EXE_inventory"))
        .args([
            "../target/reference/jellyfin-12.4.json",
            "../contracts/jellyfin.tsv",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.stdout.is_empty(),
        "missing inventory for Jellyfin 12.4.0"
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["version"], "12.4.0");
    assert_eq!(
        report["summary"],
        json!({"operations":364,"paths":294,"deprecated":12})
    );
    let mut owners = BTreeMap::<u64, (usize, usize)>::new();
    for row in report["operations"].as_array().unwrap() {
        assert_eq!(row["version"], "12.4.0");
        assert_eq!(row["status"], "ungeprüft");
        let counts = owners.entry(row["issue"].as_u64().unwrap()).or_default();
        counts.0 += 1;
        counts.1 += usize::from(row["deprecated"].as_bool().unwrap());
    }
    assert_eq!(
        owners,
        BTreeMap::from([
            (35, (7, 5)),
            (36, (4, 0)),
            (41, (13, 0)),
            (42, (6, 0)),
            (43, (5, 0)),
            (44, (6, 0)),
            (47, (5, 0)),
            (88, (27, 1)),
            (89, (14, 0)),
            (90, (40, 0)),
            (91, (18, 0)),
            (92, (5, 0)),
            (93, (22, 0)),
            (94, (11, 0)),
            (95, (14, 0)),
            (96, (4, 0)),
            (97, (23, 0)),
            (98, (11, 0)),
            (99, (30, 6)),
            (100, (40, 0)),
            (101, (17, 0)),
            (102, (16, 0)),
            (103, (26, 0)),
        ])
    );
}
