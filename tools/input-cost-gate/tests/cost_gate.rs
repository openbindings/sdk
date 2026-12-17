//! Each family owns two frozen allocation budgets. All child processes run
//! sequentially, even when libtest schedules these tests in parallel.
use serde_json::Value;
use std::collections::BTreeSet;
use std::process::Command;
use std::sync::Mutex;

static CHILD: Mutex<()> = Mutex::new(());

fn child(binary: &str, args: &[&str]) -> Vec<Value> {
    let _guard = CHILD.lock().unwrap_or_else(|e| e.into_inner());
    let output = Command::new(binary)
        .args(args)
        .output()
        .expect("start sampling child");
    assert!(
        output.status.success(),
        "{args:?}: child {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn counter(row: &Value, name: &str) -> u64 {
    row[name]
        .as_u64()
        .unwrap_or_else(|| panic!("missing numeric field {name}"))
}

fn samples(id: &str, n: u64, expected: &str) -> Vec<Value> {
    let rows = child(env!("CARGO_BIN_EXE_cost-sample"), &[id, &n.to_string()]);
    assert_eq!(rows.len(), 3);
    for r in &rows {
        assert_eq!(r["outcome"], expected, "{id} at {n}");
        for b in r["bounds"].as_array().unwrap() {
            assert!(
                b[1].as_u64().unwrap() <= b[2].as_u64().unwrap(),
                "{id} at {n}: {b}"
            );
        }
        match id {
            "validate-findings" => {
                assert_eq!(r["count"], n.min(4096));
                assert_eq!(r["complete"], n <= 4096);
            }
            "explain-required" => {
                assert_eq!(r["count"], n.min(100));
                assert_eq!(r["complete"], n <= 100);
            }
            "explain-any-wide" => {
                assert_eq!(r["count"], 1);
                assert_eq!(r["complete"], n < 100);
                let nested =
                    serde_json::json!(["nested-explanation-problems", (n + 1).min(100), 100]);
                assert!(r["bounds"].as_array().unwrap().contains(&nested));
            }
            "explain-any-deep" => {
                assert_eq!(r["count"], 1);
                assert_eq!(r["complete"], n < 30);
            }
            "compare-depth" if n == 128 => assert!(counter(r, "polls") <= 93_000),
            "kind-list" if expected == "listed" => assert_eq!(r["count"], n),
            "register-shared" if expected == "registered" => assert_eq!(r["count"], n),
            "sequence-frames" => assert_eq!(r["count"], n),
            "prefix-tail" => assert_eq!(r["count"], 3),
            "invoke-frame" => assert_eq!(r["count"], n + 2),
            "discovery-body" if expected == "found" => assert_eq!(r["count"], n),
            _ => {}
        }
    }
    rows
}

type Budget = (u64, u64, u64, &'static str); // n, requests, cumulative bytes, outcome

fn check_family(id: &str, small: Budget, large: Budget, ratio_per_thousand: u64) {
    assert!(small.0 > 0 && large.0 >= small.0 * 100);
    let read = |(n, calls, bytes, expected): Budget| {
        let rows = samples(id, n, expected);
        for r in &rows {
            assert!(
                counter(r, "calls") <= calls,
                "{id} at {n}: {} requests > {calls}",
                r["calls"]
            );
            assert!(
                counter(r, "bytes") <= bytes,
                "{id} at {n}: {} bytes > {bytes}",
                r["bytes"]
            );
        }
        rows
    };
    let a = read(small);
    let b = read(large);
    for m in ["calls", "bytes"] {
        let lo = a.iter().map(|r| counter(r, m)).min().unwrap() as u128;
        let hi = b.iter().map(|r| counter(r, m)).max().unwrap() as u128;
        assert!(
            1000 * hi <= u128::from(ratio_per_thousand) * lo,
            "{id} {m}: {} at n={} vs {} at n={}",
            hi,
            large.0,
            lo,
            small.0
        );
    }
}

macro_rules! families {
    ($($name:ident : $lo:expr, $hi:expr, $ratio:expr;)+) => {
        const NAMES: &[&str] = &[$(stringify!($name)),+];
        $(#[test]
        fn $name() {
            check_family(&stringify!($name).replace('_', "-"), $lo, $hi, $ratio);
        })+
    };
}

// The first grid size and first size at least 100x larger form the pair.
// For uniqueItems both points are on the indexed side of its small-set change.
// For heap-capped both are values the compiled lane does not admit under the
// cap, so both run on Original; smaller values decide without allocating.
// The last coefficient is ceil(1000 * (large_n / small_n)^1.2).
families! {
    json_depth: (1, 8, 835, "parsed"), (100, 21, 11919, "parsed"), 251189;
    json_nodes: (99, 15, 11209, "parsed"), (9999, 31, 1425516, "parsed"), 254206;
    json_keys: (8, 12, 3341, "parsed"), (2048, 29, 779646, "parsed"), 776047;
    json_escapes: (8, 11, 795, "parsed"), (2048, 11, 64137, "parsed"), 776047;
    json_convert: (8, 17, 2154, "parsed"), (2048, 42, 437995, "parsed"), 776047;
    json_string: (8, 16, 825, "parsed"), (2048, 25, 68859, "parsed"), 776047;
    json_equal: (8, 8, 1610, "equal"), (2048, 235, 497012, "equal"), 776047;
    lookup_location: (1, 4, 67, "located"), (256, 4, 653, "located"), 776047;
    lookup_member: (8, 0, 0, "located"), (2048, 0, 0, "located"), 776047;
    prefix_tail: (256, 6, 519, "parsed"), (65536, 6, 519, "parsed"), 776047;
    prefix_incomplete: (8, 7, 1389, "incomplete"), (2048, 22, 319930, "incomplete"), 776047;
    sequence_frames: (8, 48, 6210, "frames"), (2048, 11778, 1573338, "frames"), 776047;
    sequence_geometric: (64, 6, 591, "parsed"), (16384, 6, 19359, "parsed"), 776047;
    doc_borrow: (256, 11, 1849, "parsed"), (65536, 11, 76921, "parsed"), 776047;
    doc_owned: (256, 9, 1555, "parsed"), (65536, 9, 1555, "parsed"), 776047;
    validate_bytes: (8, 34, 9190, "conformant"), (2048, 70, 1517521, "conformant"), 776047;
    validate_owned: (8, 34, 9190, "conformant"), (2048, 70, 1517521, "conformant"), 776047;
    validate_duplicates: (8, 19, 2787, "nonconformant"), (2048, 19, 2787, "nonconformant"), 776047;
    validate_findings: (8, 152, 13340, "nonconformant"), (2048, 28350, 3002291, "nonconformant"), 776047;
    edit_batch: (2, 22, 2780, "edited"), (256, 960, 169757, "edited"), 337795;
    edit_replace: (8, 19, 3793, "edited"), (2048, 37, 747328, "edited"), 776047;
    doc_lookup: (8, 29, 4342, "located"), (2048, 5933, 1198098, "located"), 776047;
    references_chain: (8, 167, 12978, "complete"), (2048, 35385, 2987706, "complete"), 776047;
    references_cycle: (8, 185, 18371, "complete"), (2048, 35403, 4194251, "complete"), 776047;
    references_report_limit: (8, 94, 7610, "reference-report-bytes"), (2048, 113, 387662, "reference-report-bytes"), 776047;
    register_shared: (8, 174, 12061, "registered"), (2048, 40854, 3389280, "registered"), 776047;
    prepare_record: (2, 283, 25537, "ready"), (256, 8103, 1279308, "ready"), 337795;
    prepare_chain: (2, 74, 6564, "ready"), (256, 3664, 263782, "ready"), 337795;
    prepare_work_limit: (2, 129, 12785, "ready"), (256, 6, 248, "preparation-sdk-work-units"), 337795;
    eval_all: (2, 0, 0, "satisfies"), (256, 0, 0, "satisfies"), 337795;
    eval_any: (2, 4, 102, "fails"), (256, 4, 102, "fails"), 337795;
    eval_one: (2, 0, 0, "satisfies"), (256, 0, 0, "satisfies"), 337795;
    eval_enum: (2, 6, 544, "fails"), (256, 299, 47252, "fails"), 337795;
    eval_const: (8, 5, 1389, "satisfies"), (2048, 5, 339213, "satisfies"), 776047;
    eval_unique: (32, 6, 653, "satisfies"), (8192, 6, 150797, "satisfies"), 776047;
    eval_unique_repeat: (32, 7, 691, "fails"), (8192, 7, 150835, "fails"), 776047;
    eval_pattern: (8, 4, 102, "fails"), (2048, 4, 102, "fails"), 776047;
    eval_names: (8, 0, 0, "satisfies"), (2048, 0, 0, "satisfies"), 776047;
    eval_dependencies: (2, 0, 0, "satisfies"), (256, 0, 0, "satisfies"), 337795;
    eval_mixed: (8, 0, 0, "satisfies"), (2048, 0, 0, "satisfies"), 776047;
    eval_work_limit: (2, 7, 1895, "evaluation-work-limit"), (256, 7, 1895, "evaluation-work-limit"), 337795;
    explain_required: (1, 14, 1256, "fails"), (100, 475, 41062, "fails"), 251189;
    explain_enum: (2, 21, 2202, "fails"), (256, 898, 115802, "fails"), 337795;
    explain_any_wide: (2, 38, 5931, "fails"), (256, 1070, 168157, "fails"), 337795;
    explain_any_deep: (2, 101, 16071, "fails"), (256, 3017, 1905786, "fails"), 337795;
    compare_enum: (8, 43, 11997, "compatible"), (2048, 4736, 302974, "compatible"), 776047;
    compare_identity: (8, 190, 40673, "identical"), (2048, 43982, 8050396, "identical"), 776047;
    compare_refs: (2, 269, 29978, "identical"), (256, 25813, 1818348, "identical"), 337795;
    compare_interface: (2, 105, 48714, "compatible"), (256, 10730, 5888745, "compatible"), 337795;
    pull_request: (8, 28, 6295, "admitted"), (2048, 46, 749830, "admitted"), 776047;
    pull_carrier: (8, 48, 2208, "admitted"), (2048, 7476, 280885, "admitted"), 776047;
    pull_relationships: (2, 66, 12352, "conformant"), (256, 2314, 601870, "conformant"), 337795;
    pull_checked: (2, 73, 12886, "conformant"), (256, 2321, 602403, "conformant"), 337795;
    kind_description: (8, 39, 1470, "admitted"), (2048, 7467, 280147, "admitted"), 776047;
    kind_duplicate: (8, 45, 1528, "duplicate-support"), (2048, 7473, 280209, "duplicate-support"), 776047;
    kind_request: (8, 7, 423, "admitted"), (2048, 7, 423, "admitted"), 776047;
    kind_list: (10, 9, 598, "listed"), (1000, 9, 598, "listed"), 251189;
    context: (8, 0, 0, "admitted"), (2048, 0, 0, "admitted"), 776047;
    challenge: (8, 0, 0, "admitted"), (2048, 0, 0, "admitted"), 776047;
    binding_request: (8, 25, 4445, "admitted"), (2048, 25, 4445, "admitted"), 776047;
    operation_request: (8, 25, 4447, "admitted"), (2048, 25, 4447, "admitted"), 776047;
    invocation_error: (8, 5, 305, "admitted"), (2048, 5, 305, "admitted"), 776047;
    discovery_body: (128, 36, 5231, "found"), (32768, 44, 155228, "found"), 776047;
    publication: (256, 24, 4775, "published"), (65536, 24, 154919, "published"), 776047;
    version_name: (8, 0, 0, "supported"), (2048, 0, 0, "supported"), 776047;
    valid_key: (8, 0, 0, "valid"), (2048, 0, 0, "valid"), 776047;
    pointer_units: (8, 5, 175, "pointer"), (2048, 5, 28327, "pointer"), 776047;
    json_invalid_utf8: (8, 0, 0, "utf8"), (2048, 0, 0, "utf8"), 776047;
    json_to_document: (8, 4, 497, "document"), (2048, 4, 497, "document"), 776047;
    environment: (2, 29, 3462, "ready"), (256, 660, 75578, "ready"), 337795;
    resolve: (2, 5, 128, "resolved"), (256, 5, 128, "resolved"), 337795;
    dynamic_anchor: (2, 6, 163, "resolved"), (256, 6, 163, "resolved"), 337795;
    subschema: (2, 14, 392, "resolved"), (256, 14, 392, "resolved"), 337795;
    prepare_depth: (1, 209, 18292, "ready"), (128, 8316, 1050069, "ready"), 337795;
    compare_depth: (1, 27, 11118, "identical"), (128, 2734, 1159136, "identical"), 337795;
    pull_entry_limit: (2, 66, 12352, "conformant"), (256, 6, 1444, "entries"), 337795;
    kind_check: (8, 9, 598, "admitted"), (2048, 9, 598, "admitted"), 776047;
    kind_describe: (8, 9, 598, "admitted"), (2048, 9, 598, "admitted"), 776047;
    heap_cheap: (8, 4, 102, "fails"), (1000, 4, 102, "fails"), 328316;
    heap_referenced: (8, 4, 102, "fails"), (1000, 4, 102, "fails"), 328316;
    heap_capped: (512, 7, 1895, "evaluation-work-limit"), (131072, 7, 1895, "evaluation-work-limit"), 776047;
    // Echo delivery includes no automatic schema preparation or evaluation.
    invoke_frame: (8, 62, 6715, "complete"), (2048, 62, 6715, "complete"), 776047;
    invoke_terminal: (256, 28, 3012, "example-error"), (65536, 28, 303300, "example-error"), 776047;
    // Selecting the sole binding is independent of its operation's schema width.
    operation_select: (2, 21, 3763, "selected"), (256, 21, 3763, "selected"), 337795;
    operation_preflight: (2, 30, 4236, "no-prediction"), (256, 358, 52112, "no-prediction"), 337795;
    serde_depth: (1, 11, 853, "parsed"), (128, 37, 23152, "parsed"), 337795;
    register_identity: (256, 36, 6928, "registered"), (65536, 36, 757648, "registered"), 776047;
    pull_report_rows: (2, 100, 5097, "admitted"), (256, 10129, 532441, "admitted"), 337795;
    kind_disclosures: (8, 48, 2857, "admitted"), (2048, 48, 2857, "admitted"), 776047;
    kind_rejection: (8, 12, 818, "admitted"), (2048, 12, 818, "admitted"), 776047;
    publication_route: (8, 4, 83, "absent"), (2048, 4, 83, "absent"), 776047;
    origin: (8, 0, 0, "invalid-origin"), (2048, 0, 0, "invalid-origin"), 776047;
    edit_remove: (8, 24, 4782, "edited"), (2048, 43, 865598, "edited"), 776047;
    prepare_cycle: (2, 52, 6486, "ready"), (256, 82, 144771, "ready"), 337795;
    eval_wide_choices: (8, 7, 1831, "satisfies"), (2048, 7, 339655, "satisfies"), 776047;
    exact_owned: (256, 8, 1122, "parsed"), (65536, 8, 1122, "parsed"), 776047;
    exact_deserialize: (8, 12, 1769, "parsed"), (2048, 27, 339078, "parsed"), 776047;
    validate_limited: (8, 34, 9190, "conformant"), (2048, 32, 9310, "undetermined"), 776047;
    validate_limited_owned: (8, 34, 9190, "conformant"), (2048, 32, 9310, "undetermined"), 776047;
    canonical_entries: (2, 50, 6235, "located"), (256, 2672, 359242, "located"), 337795;
    compare_external: (2, 147, 27740, "compatible"), (256, 5817, 1125981, "compatible"), 337795;
    external_locate: (8, 4, 70, "located"), (2048, 4, 70, "located"), 776047;
    binding_encode: (8, 25, 6969, "encoded"), (2048, 53, 1564566, "encoded"), 776047;
    operation_encode: (8, 21, 3805, "encoded"), (2048, 44, 472279, "encoded"), 776047;
    terminal_encode: (8, 17, 2531, "encoded"), (2048, 34, 499442, "encoded"), 776047;
    prefix_number: (256, 6, 810, "parsed"), (65536, 6, 75882, "parsed"), 776047;
    number_eof: (256, 6, 810, "parsed"), (65536, 6, 75882, "parsed"), 776047;
    kind_request_bytes: (256, 9, 598, "checked"), (65536, 9, 598, "checked"), 776047;
    kind_response_bytes: (256, 9, 598, "checked"), (65536, 9, 598, "checked"), 776047;
    pull_request_bytes: (256, 9, 598, "conformant"), (65536, 9, 598, "conformant"), 776047;
    pull_response_bytes: (256, 9, 598, "conformant"), (65536, 9, 598, "conformant"), 776047;
    compare_collapse: (8, 0, 0, "incompatible"), (2048, 0, 0, "incompatible"), 776047;
}

#[test]
fn every_catalog_family_has_a_gate() {
    let names: BTreeSet<_> = NAMES.iter().map(|id| id.replace('_', "-")).collect();
    let catalog: Vec<_> = openbindings_input_cost_gate::catalog()
        .map(|f| {
            assert!(
                f.sizes.len() >= 5 && f.sizes.windows(2).all(|pair| pair[0] < pair[1]),
                "{}",
                f.id
            );
            assert!(
                f.sizes[0] > 0 && f.sizes.last().unwrap() >= &(f.sizes[0] * 100),
                "{}",
                f.id
            );
            f.id.to_owned()
        })
        .collect();
    assert_eq!(names.len(), catalog.len());
    assert_eq!(names, catalog.into_iter().collect());
}

#[test]
fn documented_boundaries() {
    for (id, n, expected) in [
        ("json-depth", 10_000, "parsed"),
        ("json-depth", 10_001, "depth-limit"),
        ("json-nodes", 999_999, "parsed"),
        ("json-nodes", 1_000_000, "node-limit"),
        ("doc-borrow", 33_554_432, "parsed"),
        ("doc-borrow", 33_554_433, "byte-limit"),
        ("doc-owned", 33_554_432, "parsed"),
        ("doc-owned", 33_554_433, "byte-limit"),
        ("serde-depth", 128, "parsed"),
        ("serde-depth", 129, "conversion-limit"),
        ("prepare-depth", 256, "ready"),
        ("prepare-depth", 257, "schema-depth-limit"),
        ("prefix-number", 33_554_432, "parsed"),
        ("prefix-number", 33_554_433, "byte-limit"),
        ("number-eof", 33_554_432, "parsed"),
        ("number-eof", 33_554_433, "byte-limit"),
        ("kind-request-bytes", 33_554_432, "checked"),
        ("kind-request-bytes", 33_554_433, "request-bytes"),
        ("kind-response-bytes", 33_554_432, "checked"),
        ("kind-response-bytes", 33_554_433, "response-bytes"),
        ("pull-request-bytes", 33_554_432, "conformant"),
        ("pull-request-bytes", 33_554_433, "request-bytes"),
        ("pull-response-bytes", 33_554_432, "conformant"),
        ("pull-response-bytes", 33_554_433, "response-bytes"),
        ("validate-findings", 4096, "nonconformant"),
        ("validate-findings", 4097, "nonconformant"),
        ("explain-required", 100, "fails"),
        ("explain-required", 101, "fails"),
        ("explain-any-wide", 99, "fails"),
        ("explain-any-wide", 100, "fails"),
        ("explain-any-deep", 29, "fails"),
        ("explain-any-deep", 30, "fails"),
        ("compare-depth", 128, "identical"),
        ("compare-depth", 129, "depth"),
        ("kind-list", 100_000, "listed"),
        ("kind-list", 100_001, "listed-kinds"),
        ("register-shared", 100_000, "registered"),
        ("register-shared", 100_001, "schema-nodes"),
        ("register-identity", 8_388_608, "registered"),
        ("register-identity", 8_388_609, "schema-identity-bytes"),
        ("invoke-terminal", 65_536, "example-error"),
        ("invoke-terminal", 65_537, "ERR_EXECUTION_FAILED"),
        ("discovery-body", 1_048_576, "found"),
        ("discovery-body", 1_048_577, "body-limit"),
    ] {
        samples(id, n, expected);
    }
    for (id, expected) in [
        ("heap-cheap", "fails"),
        ("heap-referenced", "fails"),
        ("heap-capped", "evaluation-work-limit"),
    ] {
        for n in [1000, 50_000] {
            let rows = samples(id, n, expected);
            assert!(rows.iter().all(|r| counter(r, "overlap_peak") <= 65_536));
        }
    }
}

#[test]
fn finite_sdk_work_limits() {
    let rows = child(env!("CARGO_BIN_EXE_cost-work"), &[]);
    for (id, n, ceiling) in [
        ("compare-depth", 128, 415_000),
        ("compare-enum", 2048, 1_055_000),
        ("register-shared", 2048, 530_000),
        ("prepare-record", 256, 4_100),
        ("eval-mixed", 2048, 512_000),
        ("pull-relationships", 256, 757_000),
    ] {
        let row = rows
            .iter()
            .find(|r| r["family"] == id && r["n"] == n)
            .unwrap();
        assert!(counter(row, "completing_units") <= ceiling, "{id}: {row}");
        assert_eq!(
            counter(row, "refused_units") + 1,
            counter(row, "completing_units")
        );
    }
}
