//! Discovery and drift maintenance (`src/discover.rs`) against local
//! descriptors only: `tests/cross/` OBIs and `tests/fixtures/drift.json`. No sockets
//! and no reflection. The code under test edits no document; the edits here only
//! build inputs, through the SDK, as a hand-authored change would.
use grpc_kind_trial::{
    Catalog, Change, FieldChange, GrpcBinding, Names, ResolveError, Shape, Side, Verdict,
};
use openbindings::{ConformantDocument, Document, Edit, JsonValue};

const BASE: &str = include_str!("cross/base.obi.json");
const VARIANTS: &str = include_str!("cross/variants.obi.json");
const DRIFT: &str = include_str!("fixtures/drift.json");
const PORT: u16 = 47013;
const KEYS: [&str; 4] = [
    "lookupStock.rpc",
    "watchStock.rpc",
    "collectNotes.rpc",
    "exchangeNotes.rpc",
];
const VARIANT_KEYS: [&str; 7] = [
    "post.rpc",
    "postX.rpc",
    "get.rpc",
    "tail.rpc",
    "walk.rpc",
    "adminGet.rpc",
    "ping.rpc",
];

fn parse(text: &str) -> Document {
    Document::parse(text.replace(":PORT", &format!(":{PORT}")))
        .unwrap_or_else(|error| panic!("fixture is not JSON: {error}"))
}

fn conformant(document: &Document) -> ConformantDocument {
    document
        .validate()
        .unwrap_or_else(|refusal| panic!("{refusal}"))
        .conformant()
        .expect("a conformant OBI")
}

fn resolve(proof: &ConformantDocument, key: &str) -> GrpcBinding {
    let binding = proof
        .binding(key)
        .unwrap_or_else(|| panic!("no binding {key}"));
    GrpcBinding::resolve(&binding).unwrap_or_else(|error| panic!("{key}: {error}"))
}

/// The base fixture's four bindings, resolved from its embedded content: the pin.
fn pinned() -> Vec<GrpcBinding> {
    let proof = conformant(&parse(BASE));
    KEYS.iter().map(|key| resolve(&proof, key)).collect()
}

fn candidate(name: &str) -> Catalog {
    let fixture = JsonValue::parse(DRIFT).expect("drift fixture");
    let set = fixture
        .get("sets")
        .and_then(|sets| sets.get(name))
        .unwrap_or_else(|| panic!("no set {name}"));
    Catalog::from_content(set).unwrap_or_else(|error| panic!("{name}: {error}"))
}

fn verdicts(catalog: &Catalog) -> Vec<(String, Verdict)> {
    catalog
        .drift(&pinned())
        .into_iter()
        .map(|drift| (drift.key, drift.verdict))
        .collect()
}

fn expect(rows: [(&str, Verdict); 4]) -> Vec<(String, Verdict)> {
    rows.into_iter()
        .map(|(key, verdict)| (key.to_owned(), verdict))
        .collect()
}

fn names(name: &str) -> Names {
    Names {
        name: name.into(),
        json_name: name.into(),
    }
}

fn field(side: Side, message: &str, change: FieldChange) -> Change {
    Change::Field {
        side,
        message: message.into(),
        change,
    }
}

fn type_renamed(side: Side, pinned: &str, candidate: &str) -> Change {
    Change::MessageRenamed {
        side,
        pinned: pinned.into(),
        candidate: candidate.into(),
    }
}

fn removed(same_signature: &[&str]) -> Verdict {
    Verdict::Removed {
        same_signature: same_signature.iter().map(|s| (*s).to_owned()).collect(),
    }
}

fn changed(verdict: &Verdict) -> &[Change] {
    match verdict {
        Verdict::Changed(changes) => changes,
        other => panic!("expected changes, got {other:?}"),
    }
}

/// (wire-visible, name-visible) for each change.
fn impact(changes: &[Change]) -> Vec<(bool, bool)> {
    changes
        .iter()
        .map(|change| (change.wire_visible(), change.name_visible()))
        .collect()
}

#[test]
fn discovered_selectors_are_the_ones_the_resolver_binds() {
    let variants = parse(VARIANTS);
    let proof = conformant(&variants);
    let listed = Catalog::of(&resolve(&proof, "get.rpc")).methods();
    let summary: Vec<_> = listed
        .iter()
        .map(|m| {
            (
                m.selector.as_str(),
                m.shape,
                m.request.as_str(),
                m.response.as_str(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("Echo/Ping", Shape::ClientStreaming, "Ping", "Ping"),
            (
                "cross.ledger.v3.Ledger/Get",
                Shape::Unary,
                "cross.ledger.v3.Entry",
                "cross.ledger.v3.Entry"
            ),
            (
                "cross.ledger.v3.Ledger/Post",
                Shape::Bidirectional,
                "cross.ledger.v3.Entry",
                "cross.ledger.v3.Ack"
            ),
            (
                "cross.ledger.v3.Ledger/Tail",
                Shape::ServerStreaming,
                "cross.ledger.v3.Ack",
                "cross.ledger.v3.Entry"
            ),
            (
                "cross.ledger.v3.Ledger/Walk",
                Shape::Unary,
                "cross.ledger.v3.Tree",
                "cross.ledger.v3.Tree"
            ),
            (
                "cross.ledger.v3.LedgerX/Post",
                Shape::Unary,
                "cross.ledger.v3.Entry",
                "cross.ledger.v3.Ack"
            ),
            (
                "cross.ledger.v3.admin.Ledger/Get",
                Shape::ServerStreaming,
                "cross.ledger.v3.Ack",
                "cross.ledger.v3.Entry"
            ),
        ]
    );
    assert!(listed.iter().all(|method| method.range.is_ok()));

    // The source's content, read directly, lists the same methods.
    let value = variants.value();
    let content = value.at("/sources/rpc/data/content").expect("content");
    assert_eq!(
        Catalog::from_content(content).expect("content").methods(),
        listed
    );

    // Each listed selector, written into a binding by hand here, resolves to what
    // the listing said.
    for method in &listed {
        let selector = JsonValue::string(&method.selector).expect("string");
        let edited = variants
            .edit(&[Edit::set_at("/bindings/get.rpc/data/selector", selector)])
            .unwrap_or_else(|error| panic!("edit refused: {}", error.code()));
        let grpc = resolve(&conformant(&edited), "get.rpc");
        let path = format!("/{}", method.selector);
        assert_eq!((grpc.shape(), grpc.path()), (method.shape, path.as_str()));
        assert_eq!(grpc.method().input().full_name(), method.request);
        assert_eq!(grpc.method().output().full_name(), method.response);
        assert_eq!(
            Catalog::of(&grpc).select(&method.selector).as_ref(),
            Ok(method)
        );
    }
}

/// Recursive closures (`Tree`/`Branch`, `Entry.parent`) included.
#[test]
fn a_pin_against_its_own_descriptor_is_unchanged() {
    for (text, keys) in [(BASE, &KEYS[..]), (VARIANTS, &VARIANT_KEYS[..])] {
        let proof = conformant(&parse(text));
        let bindings: Vec<_> = keys.iter().map(|key| resolve(&proof, key)).collect();
        let catalog = Catalog::of(&bindings[0]);
        for drift in catalog.drift(&bindings) {
            assert_eq!(drift.verdict, Verdict::Unchanged, "{}", drift.key);
        }
        assert!(catalog.unbound(&bindings).is_empty());
    }
    for (key, verdict) in verdicts(&candidate("pinned")) {
        assert_eq!(verdict, Verdict::Unchanged, "{key}");
    }
}

#[test]
fn reordering_and_additions_leave_every_selection_unchanged() {
    let catalog = candidate("reordered");
    for (key, verdict) in verdicts(&catalog) {
        assert_eq!(verdict, Verdict::Unchanged, "{key}");
    }
    let unbound: Vec<_> = catalog
        .unbound(&pinned())
        .into_iter()
        .map(|method| method.selector)
        .collect();
    assert_eq!(unbound, ["local.b1.Audit/Trail", "local.b1.Stock/Restock"]);
}

#[test]
fn a_renamed_method_is_reported_with_its_counterparts_and_never_retargeted() {
    let catalog = candidate("renamed");
    assert_eq!(
        verdicts(&catalog),
        expect([
            // Two structurally equal methods: both listed, neither chosen.
            (
                "lookupStock.rpc",
                removed(&["local.b1.Stock/GetLevel", "local.b1.Stock/Peek"]),
            ),
            ("watchStock.rpc", removed(&["local.b1.Stock/watch"])),
            ("collectNotes.rpc", Verdict::Unchanged),
            ("exchangeNotes.rpc", Verdict::Unchanged),
        ])
    );
    // Byte-exact, as the resolver: a case-only rename is another selector.
    assert_eq!(
        catalog.select("local.b1.Stock/Watch"),
        Err(ResolveError::UnknownSelector("local.b1.Stock/Watch".into()))
    );
    assert_eq!(
        catalog
            .select("local.b1.Stock/watch")
            .map(|method| method.shape),
        Ok(Shape::ServerStreaming)
    );
}

#[test]
fn a_repackaged_service_offers_each_method_its_own_counterpart() {
    assert_eq!(
        verdicts(&candidate("repackaged")),
        expect([
            ("lookupStock.rpc", removed(&["local.b2.Stock/Lookup"])),
            ("watchStock.rpc", removed(&["local.b2.Stock/Watch"])),
            ("collectNotes.rpc", removed(&["local.b2.Stock/Collect"])),
            ("exchangeNotes.rpc", removed(&["local.b2.Stock/Exchange"])),
        ])
    );
}

#[test]
fn changed_streaming_flags_are_reported_and_the_pinned_shape_stands() {
    let shape = |pinned, candidate| Verdict::Changed(vec![Change::Shape { pinned, candidate }]);
    assert_eq!(
        verdicts(&candidate("shapes")),
        expect([
            ("lookupStock.rpc", Verdict::Unchanged),
            (
                "watchStock.rpc",
                shape(Shape::ServerStreaming, Shape::Unary)
            ),
            ("collectNotes.rpc", Verdict::Unchanged),
            (
                "exchangeNotes.rpc",
                shape(Shape::Bidirectional, Shape::ServerStreaming),
            ),
        ])
    );
    // §6: the pin stays authoritative; the report changed nothing.
    let pinned = pinned();
    assert_eq!(pinned[1].shape(), Shape::ServerStreaming);
    assert_eq!(pinned[3].shape(), Shape::Bidirectional);
}

#[test]
fn request_and_response_types_are_compared_by_structure_not_name() {
    let verdicts = verdicts(&candidate("types"));
    let lookup = vec![
        type_renamed(Side::Request, "local.b1.Item", "local.b1.Note"),
        field(
            Side::Request,
            "local.b1.Item",
            FieldChange::Renamed {
                number: 1,
                pinned: names("sku"),
                candidate: names("text"),
            },
        ),
        type_renamed(Side::Response, "local.b1.StockLevel", "local.b1.Level"),
    ];
    let level = || {
        Verdict::Changed(vec![type_renamed(
            Side::Response,
            "local.b1.StockLevel",
            "local.b1.Level",
        )])
    };
    assert_eq!(
        verdicts,
        expect([
            ("lookupStock.rpc", Verdict::Changed(lookup)),
            ("watchStock.rpc", level()),
            ("collectNotes.rpc", level()),
            ("exchangeNotes.rpc", Verdict::Unchanged),
        ])
    );
    // A type rename is visible to neither the wire nor JSON names; swapping the
    // request for another message with one string at number 1 moves only a name.
    assert_eq!(
        impact(changed(&verdicts[0].1)),
        [(false, false), (false, true), (false, false)]
    );
}

#[test]
fn field_drift_separates_wire_changes_from_name_changes() {
    let verdicts = verdicts(&candidate("fields"));
    let note = |side| {
        field(
            side,
            "local.b1.Note",
            FieldChange::Retyped {
                number: 1,
                name: "text".into(),
                pinned: "singular string".into(),
                candidate: "singular bytes".into(),
            },
        )
    };
    let level = [
        field(
            Side::Response,
            "local.b1.StockLevel",
            FieldChange::Renumbered {
                name: "count".into(),
                pinned: 1,
                candidate: 2,
            },
        ),
        field(
            Side::Response,
            "local.b1.StockLevel",
            FieldChange::Added {
                number: 3,
                name: "held".into(),
            },
        ),
    ];
    let item = field(
        Side::Request,
        "local.b1.Item",
        FieldChange::Renamed {
            number: 1,
            pinned: names("sku"),
            candidate: names("code"),
        },
    );
    let lookup: Vec<_> = [item].into_iter().chain(level.clone()).collect();
    let collect: Vec<_> = [note(Side::Request)].into_iter().chain(level).collect();
    assert_eq!(
        verdicts,
        expect([
            ("lookupStock.rpc", Verdict::Changed(lookup.clone())),
            ("watchStock.rpc", Verdict::Changed(lookup)),
            ("collectNotes.rpc", Verdict::Changed(collect)),
            (
                "exchangeNotes.rpc",
                Verdict::Changed(vec![note(Side::Request), note(Side::Response)]),
            ),
        ])
    );
    // Renamed: names only. Renumbered: wire only, and silent at run time (see the
    // unit tests in src/discover.rs). Added and retyped: both, conservatively.
    assert_eq!(
        impact(changed(&verdicts[0].1)),
        [(false, true), (true, false), (true, true)]
    );
    assert_eq!(
        impact(changed(&verdicts[3].1)),
        [(true, true), (true, true)]
    );
}

#[test]
fn a_candidate_outside_the_accepted_range_is_reported_not_adopted() {
    let catalog = candidate("range");
    let verdicts = verdicts(&catalog);
    let head = [
        field(
            Side::Request,
            "local.b1.Item",
            FieldChange::Retyped {
                number: 1,
                name: "sku".into(),
                pinned: "singular string".into(),
                candidate: "required string".into(),
            },
        ),
        field(
            Side::Response,
            "local.b1.StockLevel",
            FieldChange::Removed {
                number: 1,
                name: "count".into(),
            },
        ),
    ];
    for (key, verdict) in &verdicts[..2] {
        let changes = changed(verdict);
        assert_eq!(changes[..2], head, "{key}");
        assert!(
            matches!(
                &changes[2..],
                [Change::OutOfRange(ResolveError::SchemaRange(_))]
            ),
            "{key}: {changes:?}"
        );
    }
    assert_eq!(verdicts[2].1, Verdict::Changed(vec![head[1].clone()]));
    assert_eq!(verdicts[3].1, Verdict::Unchanged);
    let ranges: Vec<_> = catalog
        .methods()
        .into_iter()
        .map(|method| (method.selector, method.range.is_ok()))
        .collect();
    assert_eq!(
        ranges,
        [
            ("local.b1.Stock/Collect".to_owned(), true),
            ("local.b1.Stock/Exchange".to_owned(), true),
            ("local.b1.Stock/Lookup".to_owned(), false),
            ("local.b1.Stock/Watch".to_owned(), false),
        ]
    );
}

#[test]
fn empty_and_unbuildable_candidates_follow_the_resolver() {
    let empty = JsonValue::parse("{}").expect("JSON");
    let empty = Catalog::from_content(empty.view()).expect("an empty set builds");
    assert!(empty.methods().is_empty());
    for (key, verdict) in verdicts(&empty) {
        assert_eq!(verdict, removed(&[]), "{key}");
    }
    for content in [
        // A dangling type reference: the pool builder refuses the whole set.
        r#"{"file": [{"name": "x.proto", "syntax": "proto3", "service": [{"name": "S", "method": [
            {"name": "M", "inputType": ".Missing", "outputType": ".Missing"}]}]}]}"#,
        // A bracket-keyed extension member: refused before parsing.
        r#"{"file": [{"name": "x.proto", "syntax": "proto3", "options": {"[local.ext.audit]": true}}]}"#,
    ] {
        let content = JsonValue::parse(content).expect("JSON");
        assert!(
            matches!(
                Catalog::from_content(content.view()),
                Err(ResolveError::Descriptor(_))
            ),
            "{}",
            content.text()
        );
    }
}
