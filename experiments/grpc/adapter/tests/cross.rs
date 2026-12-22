//! Independent cross-check of the `local.grpc.ac13` adapter candidate: conformant OBIs
//! from the SDK, then `GrpcBinding::resolve`, then `GrpcBinding::authorize` without
//! dispatch. Fixtures live in `cross/` beside this file.
//!
//! No sockets: nothing listens and no handle is driven. A refusal is typed and leaves no
//! `Interaction`, so nothing can be sent; an authorized handle is dropped unused.
//!
//! Verdicts are kept apart. A `NotCovered` refusal for a form the candidate defines and
//! the prototype declares it does not implement (location-only source, string content)
//! is missing support and is reported, not failed. Any other disagreement with a case is
//! an incorrect verdict and fails. An SDK conformance verdict that disagrees with a
//! fixture is reported as an SDK or fixture divergence, never as an adapter verdict.
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use grpc_kind_trial::{
    GrantError, GrpcBinding, Host, LoopbackGrant, PROTOTYPE_KIND, Refusal, ResolveError, Scheme,
    Shape,
};
use openbindings::{ConformantDocument, Document, Edit, JsonKind, JsonRef, JsonValue};

const PORT: u16 = 47013;
const DRAFT2_PORT: u16 = 50471;
const DEADLINE: Duration = Duration::from_secs(5);

const BASE: &str = include_str!("cross/base.obi.json");
const DOCUMENTS: &str = include_str!("cross/documents.json");
const DRAFT2: &str = include_str!("cross/draft2.obi.json");
const VARIANTS: &str = include_str!("cross/variants.obi.json");

const METHOD: &str = "/sources/rpc/data/content/file/0/service/0/method";

fn with_port(text: &str) -> String {
    text.replace(":PORT", &format!(":{PORT}"))
}

fn parse(text: &str) -> Document {
    Document::parse(text).unwrap_or_else(|error| panic!("fixture is not JSON: {error}"))
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap_or_else(|error| panic!("test JSON {text:?}: {error}"))
}

fn string(text: &str) -> JsonValue {
    JsonValue::string(text).unwrap_or_else(|error| panic!("test string: {error}"))
}

fn set(pointer: &str, value: &str) -> Edit {
    Edit::set_at(pointer, json(value))
}

/// Apply edits one at a time through the SDK, so each addresses the previous result.
fn edit(document: &Document, edits: &[Edit]) -> Document {
    edits.iter().fold(document.clone(), |document, edit| {
        document
            .edit(std::slice::from_ref(edit))
            .unwrap_or_else(|error| panic!("edit refused: {}", error.code()))
    })
}

/// The SDK's conformance proof. Failing here is an SDK or fixture divergence.
fn conformant(document: &Document, id: &str) -> ConformantDocument {
    let validation = document
        .validate()
        .unwrap_or_else(|refusal| panic!("{id}: {refusal}"));
    if let Some(proof) = validation.conformant() {
        return proof;
    }
    let report = validation.report();
    let findings: Vec<_> = report.findings.iter().map(|f| (f.rule, f.code)).collect();
    panic!(
        "{id}: SDK concludes {:?} (SDK or fixture divergence, not an adapter verdict): {findings:?}",
        report.conclusion
    );
}

fn resolve(document: &ConformantDocument, key: &str) -> Result<GrpcBinding, ResolveError> {
    let binding = document
        .binding(key)
        .unwrap_or_else(|| panic!("no binding {key}"));
    GrpcBinding::resolve(&binding)
}

fn grant(destination: &str, plaintext: bool) -> LoopbackGrant {
    let destination: SocketAddr = destination.parse().expect("socket address");
    let grant = LoopbackGrant::new(destination, DEADLINE).unwrap_or_else(|error| panic!("{error}"));
    if plaintext {
        grant.elect_plaintext()
    } else {
        grant
    }
}

/// Authorize and drop the handle undriven: no RPC is opened.
fn authorize(grpc: &GrpcBinding, grant: &LoopbackGrant) -> Result<(), Refusal> {
    grpc.authorize(grant).map(drop)
}

fn text(value: JsonRef<'_>, name: &str) -> String {
    value
        .get(name)
        .and_then(JsonRef::as_str)
        .unwrap_or_else(|| panic!("fixture member {name:?} is not a string"))
        .into_owned()
}

fn shape(name: &str) -> Shape {
    match name {
        "unary" => Shape::Unary,
        "server_streaming" => Shape::ServerStreaming,
        "client_streaming" => Shape::ClientStreaming,
        "bidi_streaming" => Shape::Bidirectional,
        other => panic!("unknown shape {other:?}"),
    }
}

#[derive(Clone, Debug)]
enum Expect {
    Resolved(Shape, String),
    /// The candidate accepts the binding and resolves it through Server Reflection.
    Deferred,
    KindUnsupported,
    Refused(String),
}

fn refused(class: &str) -> Expect {
    Expect::Refused(class.to_owned())
}

fn resolved(shape: Shape, path: &str) -> Expect {
    Expect::Resolved(shape, path.to_owned())
}

fn expectation(value: JsonRef<'_>, source_class: Option<&str>) -> Expect {
    if let Some(name) = value.as_str() {
        return match name.as_ref() {
            "deferred_reflection" => Expect::Deferred,
            "kind_unsupported" => Expect::KindUnsupported,
            other => panic!("unknown expectation {other:?}"),
        };
    }
    match value.get("refused").and_then(JsonRef::as_str) {
        Some(class) if class == "source_refused" => {
            refused(source_class.expect("source_refused needs a source class"))
        }
        Some(class) => refused(&class),
        None => resolved(shape(&text(value, "shape")), &text(value, "path")),
    }
}

/// Fixture refusal classes are comparison aids; the normative fact is the refusing unit
/// and zero RPCs. Each class maps to the variant of the same unit.
fn refusal_matches(class: &str, error: &ResolveError) -> bool {
    use ResolveError as E;
    match class {
        "data_absent"
        | "data_not_object"
        | "data_unknown_member"
        | "location_missing"
        | "content_invalid_type" => matches!(error, E::SourceData(_)),
        // A present non-string location is ill-typed data before it is a bad address.
        "location_invalid" => matches!(error, E::Location(_) | E::SourceData(_)),
        "content_unknown_member" | "content_extension_member" | "content_unbuildable" => {
            matches!(error, E::Descriptor(_))
        }
        "binding_data_absent"
        | "binding_data_not_object"
        | "binding_data_unknown_member"
        | "selector_missing" => matches!(error, E::BindingData(_)),
        "selector_malformed" => matches!(error, E::Selector(_)),
        "selector_unresolved" => matches!(error, E::UnknownSelector(_)),
        "closure_out_of_range" => matches!(error, E::SchemaRange(_)),
        other => panic!("unknown refusal class {other:?}"),
    }
}

/// A source form the candidate defines and the prototype declares not covered.
fn uncovered_form(document: &ConformantDocument) -> bool {
    document
        .source("rpc")
        .and_then(|source| source.data())
        .is_some_and(|data| {
            data.kind() == JsonKind::Object
                && data
                    .get("content")
                    .is_none_or(|content| content.kind() == JsonKind::String)
        })
}

#[derive(Default)]
struct Tally {
    agreed: usize,
    missing: Vec<String>,
    pending: Vec<String>,
    incorrect: Vec<String>,
}

impl Tally {
    fn judge(
        &mut self,
        label: &str,
        expect: &Expect,
        got: &Result<GrpcBinding, ResolveError>,
        uncovered: bool,
        pending: bool,
    ) {
        // (refused before dispatch, what happened)
        let disagreement = match (expect, got) {
            (_, Err(ResolveError::NotCovered(form))) if uncovered => {
                self.missing
                    .push(format!("{label}: expected {expect:?}; not covered: {form}"));
                return;
            }
            (Expect::Resolved(shape, path), Ok(grpc))
                if grpc.shape() == *shape && grpc.path() == path.as_str() =>
            {
                None
            }
            (Expect::KindUnsupported, Err(ResolveError::KindNotCovered(_))) => None,
            (Expect::Refused(class), Err(error)) if refusal_matches(class, error) => None,
            (_, Ok(grpc)) => Some((
                false,
                format!("resolved {:?} {}", grpc.shape(), grpc.path()),
            )),
            (_, Err(error)) => Some((true, format!("refused {error:?}"))),
        };
        match disagreement {
            None => self.agreed += 1,
            Some((true, got)) if pending => self
                .pending
                .push(format!("{label}: expected {expect:?}, {got}")),
            Some((_, got)) => self
                .incorrect
                .push(format!("{label}: expected {expect:?}, {got}")),
        }
    }

    fn finish(self, what: &str) {
        for line in &self.missing {
            eprintln!("{what}: missing support: {line}");
        }
        for line in &self.pending {
            eprintln!("{what}: pending divergence: {line}");
        }
        assert!(
            self.incorrect.is_empty(),
            "{what}: {} incorrect verdict(s):\n{}",
            self.incorrect.len(),
            self.incorrect.join("\n")
        );
        assert!(self.agreed > 0, "{what}: no case agreed");
    }
}

fn patch(document: &Document, op: JsonRef<'_>, id: &str) -> Document {
    let path = text(op, "path");
    let apply = |document: &Document, edit: Edit| {
        document
            .edit(&[edit])
            .unwrap_or_else(|error| panic!("{id}: patch at {path}: {}", error.code()))
    };
    match text(op, "op").as_str() {
        "add" | "replace" => {
            let value = op.get("value").expect("patch value").to_owned();
            apply(document, Edit::set_at(path.as_str(), value))
        }
        "remove" => apply(document, Edit::remove_at(path.as_str())),
        name @ ("move" | "copy") => {
            let from = text(op, "from");
            let value = document
                .value()
                .at(&from)
                .unwrap_or_else(|| panic!("{id}: nothing at {from}"))
                .to_owned();
            let copied = apply(document, Edit::set_at(path.as_str(), value));
            if name == "move" {
                apply(&copied, Edit::remove_at(from.as_str()))
            } else {
                copied
            }
        }
        other => panic!("{id}: patch op {other:?} is not supported"),
    }
}

#[test]
fn base_fixture_reads_under_the_prototype_kind() {
    let proof = conformant(&parse(&with_port(BASE)), "base");
    let source = proof.source("rpc").expect("source rpc");
    assert_eq!(source.kind(), PROTOTYPE_KIND);
    let grpc = resolve(&proof, "lookupStock.rpc").unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(grpc.location().as_str(), format!("grpc://127.0.0.1:{PORT}"));
    assert_eq!(grpc.location().port(), PORT);
}

#[test]
fn document_cases() {
    let cases = json(&with_port(DOCUMENTS));
    let base_bindings = cases.get("base_bindings").expect("base_bindings");
    let mut tally = Tally::default();
    let mut gated = 0;
    for case in cases
        .get("cases")
        .and_then(JsonRef::elements)
        .expect("cases")
    {
        let id = text(case, "id");
        let substitute = case
            .get("substitute_port")
            .and_then(JsonRef::as_bool)
            .unwrap_or(true);
        let base = if substitute {
            with_port(BASE)
        } else {
            BASE.to_owned()
        };
        let mut document = parse(&base);
        for op in case
            .get("patch")
            .and_then(JsonRef::elements)
            .expect("patch")
        {
            document = patch(&document, op, &id);
        }
        let expect = case.get("expect").expect("expect");
        if let Some(rules) = expect.get("obi").and_then(|obi| obi.get("invalid")) {
            // The SDK gate: an invalid document never reaches the adapter.
            let validation = document
                .validate()
                .unwrap_or_else(|refusal| panic!("{id}: {refusal}"));
            assert!(
                validation.conformant().is_none(),
                "{id}: SDK proves conformant a document the case declares invalid (SDK or fixture divergence)"
            );
            let rules: Vec<String> = rules
                .elements()
                .expect("rules")
                .map(|rule| rule.as_str().expect("rule").into_owned())
                .collect();
            assert!(
                validation
                    .report()
                    .findings
                    .iter()
                    .any(|finding| rules.iter().any(|rule| rule == finding.rule)),
                "{id}: no SDK finding for {rules:?}"
            );
            gated += 1;
            continue;
        }
        let proof = conformant(&document, &id);
        let source_class = expect
            .get("sources")
            .and_then(|sources| sources.get("rpc"))
            .and_then(|source| source.get("refused"))
            .and_then(JsonRef::as_str)
            .map(|class| class.into_owned());
        let overrides = expect.get("bindings");
        let pending = case
            .get("pending")
            .and_then(JsonRef::as_bool)
            .unwrap_or(false);
        let uncovered = uncovered_form(&proof);
        let bindings = proof.bindings().expect("bindings");
        assert!(!bindings.is_empty(), "{id}: no bindings");
        for binding in bindings {
            let key = binding.key();
            let want = overrides
                .and_then(|o| o.get(key))
                .or_else(|| overrides.and_then(|o| o.get("*")))
                .or_else(|| base_bindings.get(key))
                .unwrap_or_else(|| panic!("{id}: no expectation for {key}"));
            let want = expectation(want, source_class.as_deref());
            let got = GrpcBinding::resolve(&binding);
            tally.judge(&format!("{id} {key}"), &want, &got, uncovered, pending);
        }
    }
    assert_eq!(gated, 7, "SDK-gated cases");
    tally.finish("documents");
}

#[derive(Clone, Copy, Debug)]
enum Sel {
    Resolves(Shape, &'static str),
    /// A string outside `<service>/<method>`.
    Malformed,
    /// Not a string: ill-typed binding data.
    NotString,
    /// Well-formed; no byte-exact match. The error carries the selector unchanged.
    Unresolved,
}

const SELECTORS: &[(&str, &str, Sel)] = &[
    (
        "SEL-001",
        r#""local.b1.Stock/Lookup""#,
        Sel::Resolves(Shape::Unary, "/local.b1.Stock/Lookup"),
    ),
    (
        "SEL-002",
        r#""local.b1.Stock/Watch""#,
        Sel::Resolves(Shape::ServerStreaming, "/local.b1.Stock/Watch"),
    ),
    (
        "SEL-003",
        r#""local.b1.Stock/Collect""#,
        Sel::Resolves(Shape::ClientStreaming, "/local.b1.Stock/Collect"),
    ),
    (
        "SEL-004",
        r#""local.b1.Stock/Exchange""#,
        Sel::Resolves(Shape::Bidirectional, "/local.b1.Stock/Exchange"),
    ),
    ("SEL-101", r#""local.b1.Stock.Lookup""#, Sel::Malformed),
    ("SEL-102", r#""/local.b1.Stock/Lookup""#, Sel::Malformed),
    ("SEL-103", r#""local.b1.Stock/Lookup/""#, Sel::Malformed),
    ("SEL-104", r#""local.b1.Stock/""#, Sel::Malformed),
    ("SEL-105", r#""/Lookup""#, Sel::Malformed),
    ("SEL-106", r#""""#, Sel::Malformed),
    ("SEL-107", "42", Sel::NotString),
    ("SEL-108", "null", Sel::NotString),
    ("SEL-109", r#"["local.b1.Stock/Lookup"]"#, Sel::NotString),
    ("SEL-201", r#""local.b1.stock/Lookup""#, Sel::Unresolved),
    ("SEL-202", r#""local.b1.Stock/lookup""#, Sel::Unresolved),
    ("SEL-203", r#"".local.b1.Stock/Lookup""#, Sel::Unresolved),
    ("SEL-204", r#""Stock/Lookup""#, Sel::Unresolved),
    ("SEL-205", r#""b1.Stock/Lookup""#, Sel::Unresolved),
    ("SEL-206", r#""local.b1.Stock/Missing""#, Sel::Unresolved),
    ("SEL-207", r#""local.b1.Ѕtock/Lookup""#, Sel::Unresolved),
    ("SEL-208", r#""local.b1.Stock/Lookup ""#, Sel::Unresolved),
    ("SEL-209", r#""local.b1/Stock.Lookup""#, Sel::Unresolved),
    ("SEL-210", r#""local.b1.Item/Lookup""#, Sel::Unresolved),
    (
        "SEL-211",
        r#""local.b1.Stock/Lookup\u0000""#,
        Sel::Unresolved,
    ),
    // JSON escapes are text: the decoded value is the selector.
    (
        "X-SEL-01",
        r#""local.b1.Stock/Lookup""#,
        Sel::Resolves(Shape::Unary, "/local.b1.Stock/Lookup"),
    ),
    ("X-SEL-02", r#""local.b1.Stock//Lookup""#, Sel::Malformed),
    (
        "X-SEL-03",
        r#""local.b1.Stock/Lookup?x=1""#,
        Sel::Unresolved,
    ),
    ("X-SEL-04", r#""local.b1.Stock/LOOKUP""#, Sel::Unresolved),
    (
        "X-SEL-05",
        r#"{"service": "local.b1.Stock", "method": "Lookup"}"#,
        Sel::NotString,
    ),
    ("X-SEL-06", "true", Sel::NotString),
];

#[test]
fn selector_cases() {
    let base = parse(&with_port(BASE));
    let long: [(&'static str, &'static str, Sel); 2] = [
        (
            "X-SEL-07",
            format!("\"{}/Lookup\"", "a".repeat(65_536)).leak(),
            Sel::Unresolved,
        ),
        (
            "X-SEL-08",
            format!("\"local.b1.Stock/{}\"", "L".repeat(65_536)).leak(),
            Sel::Unresolved,
        ),
    ];
    let mut incorrect = Vec::new();
    for &(id, selector, want) in SELECTORS.iter().chain(&long) {
        let document = edit(
            &base,
            &[set("/bindings/lookupStock.rpc/data/selector", selector)],
        );
        let got = resolve(&conformant(&document, id), "lookupStock.rpc");
        let agrees = match (want, &got) {
            (Sel::Resolves(shape, path), Ok(grpc)) => grpc.shape() == shape && grpc.path() == path,
            (Sel::Malformed, Err(ResolveError::Selector(_))) => true,
            (Sel::NotString, Err(ResolveError::BindingData(_))) => true,
            (Sel::Unresolved, Err(ResolveError::UnknownSelector(reported))) => {
                json(selector).view().as_str().as_deref() == Some(reported.as_str())
            }
            _ => false,
        };
        if !agrees {
            let got = match &got {
                Ok(grpc) => format!("resolved {:?} {}", grpc.shape(), grpc.path()),
                Err(error) => format!("refused {error:?}"),
            };
            incorrect.push(format!("{id}: expected {want:?}, {got:.200}"));
        }
    }
    assert!(
        incorrect.is_empty(),
        "incorrect selector verdicts:\n{}",
        incorrect.join("\n")
    );
}

/// `Some((scheme, host as written, is a DNS name, port))` for a valid dial address.
type Dial = Option<(Option<Scheme>, &'static str, bool, u16)>;

const LOCATIONS: &[(&str, &str, Dial)] = &[
    (
        "L-001",
        "grpc://127.0.0.1:50051",
        Some((Some(Scheme::Plaintext), "127.0.0.1", false, 50051)),
    ),
    (
        "L-002",
        "grpcs://127.0.0.1:50051",
        Some((Some(Scheme::Tls), "127.0.0.1", false, 50051)),
    ),
    (
        "L-003",
        "127.0.0.1:50051",
        Some((None, "127.0.0.1", false, 50051)),
    ),
    (
        "L-004",
        "grpc://[::1]:50051",
        Some((Some(Scheme::Plaintext), "[::1]", false, 50051)),
    ),
    ("L-005", "[::1]:50051", Some((None, "[::1]", false, 50051))),
    (
        "L-006",
        "grpc://localhost:50051",
        Some((Some(Scheme::Plaintext), "localhost", true, 50051)),
    ),
    (
        "L-007",
        "grpc://127.0.0.1:443",
        Some((Some(Scheme::Plaintext), "127.0.0.1", false, 443)),
    ),
    (
        "L-008",
        "grpc://127.0.0.1:65535",
        Some((Some(Scheme::Plaintext), "127.0.0.1", false, 65535)),
    ),
    (
        "L-009",
        "grpc://127.0.0.1:1",
        Some((Some(Scheme::Plaintext), "127.0.0.1", false, 1)),
    ),
    ("L-101", "grpc://127.0.0.1", None),
    ("L-102", "127.0.0.1", None),
    ("L-103", "http://127.0.0.1:50051", None),
    ("L-104", "GRPC://127.0.0.1:50051", None),
    ("L-105", "dns:///127.0.0.1:50051", None),
    ("L-106", "unix:///tmp/stock.sock", None),
    ("L-107", "grpc://127.0.0.1:50051/", None),
    ("L-108", "grpc://127.0.0.1:50051/local.b1.Stock", None),
    ("L-109", "grpc://127.0.0.1:50051?x=1", None),
    ("L-110", "grpc://127.0.0.1:50051#f", None),
    ("L-111", "grpc://user@127.0.0.1:50051", None),
    ("L-112", "grpc://::1:50051", None),
    ("L-113", "grpc://:50051", None),
    ("L-114", " grpc://127.0.0.1:50051", None),
    ("L-116", "grpc://127.0.0.1:65536", None),
    ("L-117", "grpc://127.0.0.1:PORT", None),
    ("L-118", "grpc://127.0.0.1:+80", None),
    ("L-119", "grpc://[::1]50051", None),
    ("L-120", "", None),
    (
        "X-L-01",
        "grpcs://[::ffff:127.0.0.1]:1",
        Some((Some(Scheme::Tls), "[::ffff:127.0.0.1]", false, 1)),
    ),
    ("X-L-02", "grpc://127.0.0.1:50051 ", None),
    ("X-L-03", "grpc://127.0.0.1:99999999999999999999", None),
    ("X-L-04", "grpc://-stock.test:1", None),
    ("X-L-05", "grpc://[::1]", None),
    ("X-L-06", "grpc://[::1%25lo0]:1", None),
];

fn host_text(host: &Host) -> (String, bool) {
    match host {
        Host::Ip(IpAddr::V6(ip)) => (format!("[{ip}]"), false),
        Host::Ip(ip) => (ip.to_string(), false),
        Host::Dns(name) => (name.clone(), true),
    }
}

#[test]
fn location_cases() {
    let base = parse(&with_port(BASE));
    let extra: [(&'static str, &'static str, Dial); 2] = [
        (
            "X-L-07",
            format!("grpc://{}.test:1", "a".repeat(64)).leak(),
            None,
        ),
        (
            "X-L-08",
            format!("grpc://{}test:1", "a.".repeat(130)).leak(),
            None,
        ),
    ];
    let mut incorrect = Vec::new();
    for &(id, location, want) in LOCATIONS.iter().chain(&extra) {
        let document = edit(
            &base,
            &[Edit::set_at("/sources/rpc/data/location", string(location))],
        );
        let got = resolve(&conformant(&document, id), "lookupStock.rpc");
        let agrees = match (want, &got) {
            (Some((scheme, host, dns, port)), Ok(grpc)) => {
                let dial = grpc.location();
                dial.scheme() == scheme
                    && host_text(dial.host()) == (host.to_owned(), dns)
                    && dial.port() == port
                    && dial.as_str() == location
            }
            (None, Err(ResolveError::Location(_))) => true,
            _ => false,
        };
        if !agrees {
            let got = match &got {
                Ok(grpc) => format!("valid {:?}", grpc.location()),
                Err(error) => format!("refused {error:?}"),
            };
            incorrect.push(format!("{id} {location:.80?}: expected {want:?}, {got}"));
        }
    }
    // L-201 is pending (Q-06): a leading-zero port may be refused or read as decimal.
    let document = edit(
        &base,
        &[set(
            "/sources/rpc/data/location",
            r#""grpc://127.0.0.1:080""#,
        )],
    );
    match resolve(&conformant(&document, "L-201"), "lookupStock.rpc") {
        Ok(grpc) => {
            assert_eq!(grpc.location().port(), 80, "L-201");
            eprintln!("locations: pending L-201: leading-zero port accepted as 80");
        }
        Err(ResolveError::Location(_)) => eprintln!("locations: pending L-201: refused"),
        Err(error) => incorrect.push(format!("L-201: refused as {error:?}")),
    }
    // L-115 is unresolved: the draft does not say whether port 0 is a syntax error or
    // valid syntax that no grant can authorize. Only the syntax verdict is observed here;
    // an acceptance is not evidence of a dial capability, and authorization is not run.
    let document = edit(
        &base,
        &[set("/sources/rpc/data/location", r#""grpc://127.0.0.1:0""#)],
    );
    match resolve(&conformant(&document, "L-115"), "lookupStock.rpc") {
        Ok(grpc)
            if grpc.location().port() == 0 && grpc.location().as_str() == "grpc://127.0.0.1:0" =>
        {
            eprintln!(
                "locations: unresolved L-115: port 0 accepted as syntax; authorization not inferred"
            )
        }
        Ok(grpc) => incorrect.push(format!("L-115: accepted as {:?}", grpc.location())),
        Err(ResolveError::Location(_)) => {
            eprintln!("locations: unresolved L-115: port 0 refused as syntax")
        }
        Err(error) => incorrect.push(format!("L-115: refused as {error:?}")),
    }
    assert!(
        incorrect.is_empty(),
        "incorrect location verdicts:\n{}",
        incorrect.join("\n")
    );
}

#[test]
fn draft2_resolves_from_its_own_descriptor() {
    let draft = parse(DRAFT2);
    let proof = conformant(&draft, "draft2");
    for (key, shape, path, input, output) in [
        (
            "lookupItem.rpc",
            Shape::Unary,
            "/local.b1.Stock/Lookup",
            "local.b1.LookupRequest",
            "local.b1.Item",
        ),
        (
            "watchItem.rpc",
            Shape::ServerStreaming,
            "/local.b1.Stock/Watch",
            "local.b1.LookupRequest",
            "local.b1.Item",
        ),
        (
            "restock.rpc",
            Shape::ClientStreaming,
            "/local.b1.Stock/Restock",
            "local.b1.Item",
            "local.b1.Summary",
        ),
        (
            "syncItems.rpc",
            Shape::Bidirectional,
            "/local.b1.Stock/Sync",
            "local.b1.Item",
            "local.b1.Item",
        ),
    ] {
        let grpc = resolve(&proof, key).unwrap_or_else(|error| panic!("{key}: {error}"));
        assert_eq!((grpc.key(), grpc.shape(), grpc.path()), (key, shape, path));
        assert_eq!(grpc.method().input().full_name(), input, "{key}");
        assert_eq!(grpc.method().output().full_name(), output, "{key}");
        assert_eq!(grpc.location().port(), DRAFT2_PORT);
    }
    // Same package and service name as the loopback test service, different methods:
    // neither method set is known to the resolver.
    let collect = edit(
        &draft,
        &[set(
            "/bindings/restock.rpc/data/selector",
            r#""local.b1.Stock/Collect""#,
        )],
    );
    assert_eq!(
        resolve(&conformant(&collect, "draft2 Collect"), "restock.rpc").err(),
        Some(ResolveError::UnknownSelector(
            "local.b1.Stock/Collect".into()
        ))
    );
    let base = parse(&with_port(BASE));
    let restock = edit(
        &base,
        &[set(
            "/bindings/collectNotes.rpc/data/selector",
            r#""local.b1.Stock/Restock""#,
        )],
    );
    assert_eq!(
        resolve(&conformant(&restock, "base Restock"), "collectNotes.rpc").err(),
        Some(ResolveError::UnknownSelector(
            "local.b1.Stock/Restock".into()
        ))
    );
}

enum Data {
    Keep,
    Remove,
    Set(&'static str),
}

#[test]
fn draft2_data_cases() {
    let draft = parse(DRAFT2);
    let location = r#""location": "grpc://127.0.0.1:50471""#;
    let lookup = || resolved(Shape::Unary, "/local.b1.Stock/Lookup");
    let mut tally = Tally::default();
    let sources: Vec<(&str, Data, Expect)> = vec![
        ("src-embedded", Data::Keep, lookup()),
        (
            "src-location-only",
            Data::Set(r#"{"location": "grpc://127.0.0.1:50471"}"#),
            Expect::Deferred,
        ),
        ("src-data-absent", Data::Remove, refused("data_absent")),
        (
            "src-data-null",
            Data::Set("null"),
            refused("data_not_object"),
        ),
        (
            "src-data-string",
            Data::Set(r#""grpc://127.0.0.1:50471""#),
            refused("data_not_object"),
        ),
        (
            "src-legacy-fields",
            Data::Set(
                r#"{"bindingSpec": "openbindings.grpc@1", "location": "grpc://127.0.0.1:50471"}"#,
            ),
            refused("data_unknown_member"),
        ),
        (
            "src-unknown-member",
            Data::Set(r#"{"location": "grpc://127.0.0.1:50471", "tls": true}"#),
            refused("data_unknown_member"),
        ),
        (
            "src-x-member",
            Data::Set(r#"{"location": "grpc://127.0.0.1:50471", "x-note": "a"}"#),
            refused("data_unknown_member"),
        ),
        (
            "src-content-only",
            Data::Set(r#"{"content": {"file": []}}"#),
            refused("location_missing"),
        ),
        (
            "src-content-null",
            Data::Set(r#"{"location": "grpc://127.0.0.1:50471", "content": null}"#),
            refused("content_invalid_type"),
        ),
        (
            "src-content-number",
            Data::Set(r#"{"location": "grpc://127.0.0.1:50471", "content": 42}"#),
            refused("content_invalid_type"),
        ),
        (
            "src-content-empty-set",
            Data::Set(r#"{"location": "grpc://127.0.0.1:50471", "content": {}}"#),
            refused("selector_unresolved"),
        ),
        (
            "src-content-unknown-member",
            Data::Set(
                r#"{"location": "grpc://127.0.0.1:50471", "content": {"file": [], "extra": 1}}"#,
            ),
            refused("content_unknown_member"),
        ),
        (
            "src-location-bare",
            Data::Set(r#"{"location": "127.0.0.1:50471"}"#),
            Expect::Deferred,
        ),
        (
            "src-location-no-port",
            Data::Set(r#"{"location": "grpc://127.0.0.1"}"#),
            refused("location_invalid"),
        ),
        (
            "src-location-path",
            Data::Set(r#"{"location": "grpc://127.0.0.1:50471/stock"}"#),
            refused("location_invalid"),
        ),
        (
            "src-location-https",
            Data::Set(r#"{"location": "https://127.0.0.1:50471"}"#),
            refused("location_invalid"),
        ),
    ];
    for (id, data, want) in sources {
        let document = match data {
            Data::Keep => draft.clone(),
            Data::Remove => edit(&draft, &[Edit::remove_at("/sources/rpc/data")]),
            Data::Set(value) => edit(&draft, &[set("/sources/rpc/data", value)]),
        };
        let proof = conformant(&document, id);
        let got = resolve(&proof, "lookupItem.rpc");
        tally.judge(id, &want, &got, uncovered_form(&proof), false);
    }
    // An embedded schema with a bare location resolves; transport is decided at authorization.
    let bare = edit(
        &draft,
        &[set("/sources/rpc/data/location", r#""127.0.0.1:50471""#)],
    );
    let grpc = resolve(&conformant(&bare, "bare-embedded"), "lookupItem.rpc")
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(grpc.location().scheme(), None);

    let bindings: Vec<(&str, Data, Expect)> = vec![
        ("bnd-ok", Data::Keep, lookup()),
        (
            "bnd-data-absent",
            Data::Remove,
            refused("binding_data_absent"),
        ),
        (
            "bnd-data-string",
            Data::Set(r#""local.b1.Stock/Lookup""#),
            refused("binding_data_not_object"),
        ),
        (
            "bnd-streaming-flag",
            Data::Set(r#"{"selector": "local.b1.Stock/Lookup", "streaming": true}"#),
            refused("binding_data_unknown_member"),
        ),
        (
            "bnd-path-form",
            Data::Set(r#"{"selector": "/local.b1.Stock/Lookup"}"#),
            refused("selector_malformed"),
        ),
        (
            "bnd-leading-dot",
            Data::Set(r#"{"selector": ".local.b1.Stock/Lookup"}"#),
            refused("selector_unresolved"),
        ),
        (
            "bnd-case-mismatch",
            Data::Set(r#"{"selector": "local.b1.stock/Lookup"}"#),
            refused("selector_unresolved"),
        ),
        (
            "bnd-unqualified",
            Data::Set(r#"{"selector": "Stock/Lookup"}"#),
            refused("selector_unresolved"),
        ),
    ];
    for (id, data, want) in bindings {
        let document = match data {
            Data::Keep => draft.clone(),
            Data::Remove => edit(&draft, &[Edit::remove_at("/bindings/lookupItem.rpc/data")]),
            Data::Set(value) => edit(&draft, &[set("/bindings/lookupItem.rpc/data", value)]),
        };
        let proof = conformant(&document, id);
        let got = resolve(&proof, "lookupItem.rpc");
        tally.judge(id, &want, &got, uncovered_form(&proof), false);
    }
    // Undetermined offline: only live reflection could answer.
    let live = edit(
        &draft,
        &[
            set("/sources/rpc/data", &format!("{{{location}}}")),
            set(
                "/bindings/lookupItem.rpc/data/selector",
                r#""local.b1.Stock/Nope""#,
            ),
        ],
    );
    let proof = conformant(&live, "bnd-reflection-unknown");
    let got = resolve(&proof, "lookupItem.rpc");
    tally.judge(
        "bnd-reflection-unknown",
        &Expect::Deferred,
        &got,
        uncovered_form(&proof),
        false,
    );

    // core-top-level-selector: the SDK refuses the pre-kind grammar before the kind reads it.
    let stale = edit(
        &draft,
        &[
            set(
                "/bindings/lookupItem.rpc/selector",
                r#""local.b1.Stock/Lookup""#,
            ),
            Edit::remove_at("/bindings/lookupItem.rpc/data"),
        ],
    );
    let validation = stale
        .validate()
        .unwrap_or_else(|refusal| panic!("{refusal}"));
    assert!(
        validation.conformant().is_none(),
        "core-top-level-selector: SDK divergence"
    );
    tally.finish("draft2 data");
}

#[test]
fn variants_follow_the_descriptor() {
    let variants = parse(&with_port(VARIANTS));
    let proof = conformant(&variants, "variants");
    for (key, shape, path, input, output) in [
        (
            "post.rpc",
            Shape::Bidirectional,
            "/cross.ledger.v3.Ledger/Post",
            "cross.ledger.v3.Entry",
            "cross.ledger.v3.Ack",
        ),
        (
            "postX.rpc",
            Shape::Unary,
            "/cross.ledger.v3.LedgerX/Post",
            "cross.ledger.v3.Entry",
            "cross.ledger.v3.Ack",
        ),
        (
            "get.rpc",
            Shape::Unary,
            "/cross.ledger.v3.Ledger/Get",
            "cross.ledger.v3.Entry",
            "cross.ledger.v3.Entry",
        ),
        (
            "tail.rpc",
            Shape::ServerStreaming,
            "/cross.ledger.v3.Ledger/Tail",
            "cross.ledger.v3.Ack",
            "cross.ledger.v3.Entry",
        ),
        (
            "walk.rpc",
            Shape::Unary,
            "/cross.ledger.v3.Ledger/Walk",
            "cross.ledger.v3.Tree",
            "cross.ledger.v3.Tree",
        ),
        (
            "adminGet.rpc",
            Shape::ServerStreaming,
            "/cross.ledger.v3.admin.Ledger/Get",
            "cross.ledger.v3.Ack",
            "cross.ledger.v3.Entry",
        ),
        (
            "ping.rpc",
            Shape::ClientStreaming,
            "/Echo/Ping",
            "Ping",
            "Ping",
        ),
    ] {
        let grpc = resolve(&proof, key).unwrap_or_else(|error| panic!("{key}: {error}"));
        assert_eq!((grpc.key(), grpc.shape(), grpc.path()), (key, shape, path));
        assert_eq!(grpc.method().input().full_name(), input, "{key}");
        assert_eq!(grpc.method().output().full_name(), output, "{key}");
    }
    for selector in [
        "Ledger/Get",
        "v3.Ledger/Get",
        "cross.ledger.v3.Ledger/Ping",
        "cross.ledger.v3.LedgerX/Get",
        "cross.ledger.v3.admin.Ledger/Post",
        "cross.ledger.v3/Ledger.Get",
        "cross.ledger.v3.Entry/Get",
        ".Echo/Ping",
        "Echo/ping",
        "local.b1.Stock/Lookup",
        "local.b1.Stock/Restock",
    ] {
        let document = edit(
            &variants,
            &[Edit::set_at(
                "/bindings/get.rpc/data/selector",
                string(selector),
            )],
        );
        assert_eq!(
            resolve(&conformant(&document, selector), "get.rpc").err(),
            Some(ResolveError::UnknownSelector(selector.into())),
            "{selector}"
        );
    }
}

#[test]
fn base_variations_follow_the_descriptor() {
    let base = parse(&with_port(BASE));
    let method = |index: usize, member: &str| format!("{METHOD}/{index}/{member}");
    let check = |document: &Document, id: &str, cases: &[(&str, Shape, &str)]| {
        let proof = conformant(document, id);
        for &(key, shape, path) in cases {
            let grpc = resolve(&proof, key).unwrap_or_else(|error| panic!("{id} {key}: {error}"));
            assert_eq!((grpc.shape(), grpc.path()), (shape, path), "{id} {key}");
        }
        proof
    };

    // Renamed service and method.
    let renamed = edit(
        &base,
        &[
            Edit::set_at(
                "/sources/rpc/data/content/file/0/service/0/name",
                string("Depot"),
            ),
            Edit::set_at(method(1, "name").as_str(), string("Observe")),
            Edit::set_at(
                "/bindings/watchStock.rpc/data/selector",
                string("local.b1.Depot/Observe"),
            ),
        ],
    );
    let proof = check(
        &renamed,
        "renamed",
        &[(
            "watchStock.rpc",
            Shape::ServerStreaming,
            "/local.b1.Depot/Observe",
        )],
    );
    assert_eq!(
        resolve(&proof, "lookupStock.rpc").err(),
        Some(ResolveError::UnknownSelector(
            "local.b1.Stock/Lookup".into()
        ))
    );

    // Streaming flags permuted: shapes follow the flags, never the method names.
    let permuted = edit(
        &base,
        &[
            set(&method(0, "clientStreaming"), "true"),
            set(&method(0, "serverStreaming"), "true"),
            set(&method(1, "clientStreaming"), "true"),
            set(&method(1, "serverStreaming"), "false"),
            set(&method(2, "clientStreaming"), "false"),
            set(&method(2, "serverStreaming"), "true"),
            Edit::remove_at(method(3, "clientStreaming").as_str()),
            Edit::remove_at(method(3, "serverStreaming").as_str()),
        ],
    );
    check(
        &permuted,
        "permuted",
        &[
            (
                "lookupStock.rpc",
                Shape::Bidirectional,
                "/local.b1.Stock/Lookup",
            ),
            (
                "watchStock.rpc",
                Shape::ClientStreaming,
                "/local.b1.Stock/Watch",
            ),
            (
                "collectNotes.rpc",
                Shape::ServerStreaming,
                "/local.b1.Stock/Collect",
            ),
            (
                "exchangeNotes.rpc",
                Shape::Unary,
                "/local.b1.Stock/Exchange",
            ),
        ],
    );

    // Request type from the descriptor, not from the operation's schema.
    let retyped = edit(
        &base,
        &[Edit::set_at(
            method(0, "inputType").as_str(),
            string(".local.b1.Note"),
        )],
    );
    let proof = check(
        &retyped,
        "retyped",
        &[("lookupStock.rpc", Shape::Unary, "/local.b1.Stock/Lookup")],
    );
    let grpc = resolve(&proof, "lookupStock.rpc").expect("retyped");
    assert_eq!(grpc.method().input().full_name(), "local.b1.Note");

    // Repackaged throughout, selectors included.
    let repackaged = parse(&with_port(BASE).replace("local.b1", "local.b9"));
    check(
        &repackaged,
        "repackaged",
        &[
            ("lookupStock.rpc", Shape::Unary, "/local.b9.Stock/Lookup"),
            (
                "watchStock.rpc",
                Shape::ServerStreaming,
                "/local.b9.Stock/Watch",
            ),
            (
                "collectNotes.rpc",
                Shape::ClientStreaming,
                "/local.b9.Stock/Collect",
            ),
            (
                "exchangeNotes.rpc",
                Shape::Bidirectional,
                "/local.b9.Stock/Exchange",
            ),
        ],
    );
    let stale = edit(
        &repackaged,
        &[Edit::set_at(
            "/bindings/lookupStock.rpc/data/selector",
            string("local.b1.Stock/Lookup"),
        )],
    );
    assert_eq!(
        resolve(&conformant(&stale, "stale"), "lookupStock.rpc").err(),
        Some(ResolveError::UnknownSelector(
            "local.b1.Stock/Lookup".into()
        ))
    );
}

/// A file whose messages nest `levels` deep: well-formed at every depth.
fn nested_file(levels: usize) -> JsonValue {
    let mut text = String::from(
        r#"{"name": "deep.proto", "package": "deep", "syntax": "proto3", "messageType": ["#,
    );
    text.push_str(&r#"{"name": "N", "nestedType": ["#.repeat(levels));
    text.push_str(&"]}".repeat(levels));
    text.push_str("]}");
    json(&text)
}

#[test]
fn untrusted_nesting_stays_bounded() {
    let base = parse(&with_port(BASE));
    let file = "/sources/rpc/data/content/file/-";

    let shallow = edit(&base, &[Edit::set_at(file, nested_file(10))]);
    let grpc = resolve(&conformant(&shallow, "nest-10"), "lookupStock.rpc")
        .unwrap_or_else(|error| panic!("nest-10: {error}"));
    assert_eq!(grpc.shape(), Shape::Unary);

    // Far past the adapter's nesting bound and well inside the SDK's: a whole-source
    // refusal before any pool is built, not exhaustion.
    let deep = edit(&base, &[Edit::set_at(file, nested_file(1_000))]);
    let got = resolve(&conformant(&deep, "nest-1000"), "lookupStock.rpc");
    assert!(
        matches!(got, Err(ResolveError::Descriptor(_))),
        "nest-1000: {got:?}"
    );

    // Deep content of the wrong type is refused without traversal.
    let depth = 2_000;
    let array = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    let deep_array = edit(&base, &[set("/sources/rpc/data/content", &array)]);
    let got = resolve(&conformant(&deep_array, "deep-array"), "lookupStock.rpc");
    assert!(
        matches!(got, Err(ResolveError::SourceData(_))),
        "deep-array: {got:?}"
    );

    // An extension member far down is still found.
    let mut message = String::from(r#"{"name": "M", "options": {"[local.ext.deep]": true}}"#);
    for _ in 0..40 {
        message = format!(r#"{{"name": "W", "nestedType": [{message}]}}"#);
    }
    let hidden = edit(
        &base,
        &[set(
            "/sources/rpc/data/content/file/0/messageType/-",
            &message,
        )],
    );
    let got = resolve(&conformant(&hidden, "deep-extension"), "lookupStock.rpc");
    assert!(
        matches!(got, Err(ResolveError::Descriptor(_))),
        "deep-extension: {got:?}"
    );
}

#[derive(Clone, Copy, Debug)]
enum Auth {
    Authorized,
    ElectionRequired,
    /// TLS determined: missing support in the prototype. No plaintext election
    /// downgrades it, and it is decided before the recipient.
    TlsNotCovered,
    NotAuthorized,
    Mismatch,
}

/// (id, location, grant destination, plaintext elected, expected)
const AUTHORIZE: &[(&str, &str, &str, bool, Auth)] = &[
    (
        "T-001",
        "grpc://127.0.0.1:47013",
        "127.0.0.1:47013",
        false,
        Auth::Authorized,
    ),
    (
        "T-002",
        "grpcs://127.0.0.1:47013",
        "127.0.0.1:47013",
        false,
        Auth::TlsNotCovered,
    ),
    (
        "T-003",
        "127.0.0.1:47013",
        "127.0.0.1:47013",
        false,
        Auth::ElectionRequired,
    ),
    (
        "T-004",
        "127.0.0.1:47013",
        "127.0.0.1:47013",
        true,
        Auth::Authorized,
    ),
    // Accepted rule: a plaintext election never downgrades grpcs://.
    (
        "T-007",
        "grpcs://127.0.0.1:47013",
        "127.0.0.1:47013",
        true,
        Auth::TlsNotCovered,
    ),
    (
        "T-008",
        "grpc://127.0.0.1:443",
        "127.0.0.1:443",
        false,
        Auth::Authorized,
    ),
    (
        "T-009",
        "grpcs://127.0.0.1:80",
        "127.0.0.1:80",
        false,
        Auth::TlsNotCovered,
    ),
    (
        "T-010",
        "grpc://[::1]:47013",
        "[::1]:47013",
        false,
        Auth::Authorized,
    ),
    // No target override in the prototype; the location's name is never resolved.
    (
        "T-101",
        "grpc://example.invalid:443",
        "127.0.0.1:47013",
        false,
        Auth::NotAuthorized,
    ),
    (
        "X-A01",
        "grpc://127.0.0.2:47013",
        "127.0.0.1:47013",
        false,
        Auth::Mismatch,
    ),
    (
        "X-A02",
        "grpc://127.0.0.1:47014",
        "127.0.0.1:47013",
        false,
        Auth::Mismatch,
    ),
    (
        "X-A03",
        "grpc://[::1]:47013",
        "127.0.0.1:47013",
        false,
        Auth::Mismatch,
    ),
    (
        "X-A04",
        "grpc://127.0.0.1:47013",
        "[::1]:47013",
        false,
        Auth::Mismatch,
    ),
    (
        "X-A05",
        "grpc://[::ffff:127.0.0.1]:47013",
        "127.0.0.1:47013",
        false,
        Auth::Mismatch,
    ),
    (
        "X-A06",
        "grpc://localhost:47013",
        "127.0.0.1:47013",
        false,
        Auth::NotAuthorized,
    ),
    (
        "X-A07",
        "grpc://localhost:47013",
        "127.0.0.1:47013",
        true,
        Auth::NotAuthorized,
    ),
    // The transport decision precedes the recipient: elected grpcs:// at another
    // recipient is TLS, not a mismatch.
    (
        "X-A08",
        "grpcs://127.0.0.2:47013",
        "127.0.0.1:47013",
        true,
        Auth::TlsNotCovered,
    ),
    (
        "X-A09",
        "127.0.0.2:47013",
        "127.0.0.1:47013",
        true,
        Auth::Mismatch,
    ),
    (
        "X-A10",
        "grpc://127.0.0.2:443",
        "127.0.0.2:443",
        false,
        Auth::Authorized,
    ),
    // Port numbers never imply security, in either direction.
    (
        "X-A11",
        "grpcs://127.0.0.1:80",
        "127.0.0.1:80",
        true,
        Auth::TlsNotCovered,
    ),
    // A DNS-named grpcs:// is refused as TLS before any name is considered.
    (
        "X-A12",
        "grpcs://localhost:47013",
        "127.0.0.1:47013",
        true,
        Auth::TlsNotCovered,
    ),
    // An election is redundant for grpc://, never a widening.
    (
        "X-A13",
        "grpc://127.0.0.1:47013",
        "127.0.0.1:47013",
        true,
        Auth::Authorized,
    ),
    (
        "X-A14",
        "127.0.0.2:47013",
        "127.0.0.1:47013",
        false,
        Auth::ElectionRequired,
    ),
];

// Authorization builds a lazy channel, so it runs inside a runtime; nothing is driven.
#[tokio::test]
async fn authorization_without_dispatch() {
    let base = parse(&with_port(BASE));
    let mut incorrect = Vec::new();
    for &(id, location, destination, plaintext, want) in AUTHORIZE {
        let document = edit(
            &base,
            &[Edit::set_at("/sources/rpc/data/location", string(location))],
        );
        let grpc = resolve(&conformant(&document, id), "lookupStock.rpc")
            .unwrap_or_else(|error| panic!("{id}: {error}"));
        let grant = grant(destination, plaintext);
        let got = authorize(&grpc, &grant);
        let agrees = match (want, &got) {
            (Auth::Authorized, Ok(())) => grpc.location().as_str() == location,
            (Auth::ElectionRequired, Err(Refusal::TransportElectionRequired)) => true,
            (Auth::TlsNotCovered, Err(Refusal::TransportNotCovered)) => {
                eprintln!(
                    "authorize: missing support: {id}: TLS transport (refused, never downgraded)"
                );
                true
            }
            (Auth::NotAuthorized, Err(Refusal::DestinationNotAuthorized(_))) => true,
            (
                Auth::Mismatch,
                Err(Refusal::DestinationMismatch {
                    location: reported,
                    authorized,
                }),
            ) => reported == location && *authorized == grant.destination(),
            _ => false,
        };
        if !agrees {
            incorrect.push(format!("{id}: {location} under {destination} (plaintext {plaintext}): expected {want:?}, got {got:?}"));
        }
    }
    assert!(
        incorrect.is_empty(),
        "incorrect authorization verdicts:\n{}",
        incorrect.join("\n")
    );
}

// Every shape's handle is obtained, from three unrelated descriptors, and dropped unsent.
#[tokio::test]
async fn every_binding_authorizes_only_its_own_destination() {
    for (id, text, port, count) in [
        ("base", with_port(BASE), PORT, 4),
        ("draft2", DRAFT2.to_owned(), DRAFT2_PORT, 4),
        ("variants", with_port(VARIANTS), PORT, 7),
    ] {
        let proof = conformant(&parse(&text), id);
        let bindings = proof.bindings().expect("bindings");
        assert_eq!(bindings.len(), count, "{id}");
        let exact = grant(&format!("127.0.0.1:{port}"), false);
        let other = grant(&format!("127.0.0.1:{}", port + 1), true);
        for binding in bindings {
            let grpc = GrpcBinding::resolve(&binding)
                .unwrap_or_else(|error| panic!("{id} {}: {error}", binding.key()));
            assert_eq!(authorize(&grpc, &exact), Ok(()), "{id} {}", grpc.key());
            assert!(
                matches!(
                    authorize(&grpc, &other),
                    Err(Refusal::DestinationMismatch { .. })
                ),
                "{id} {}: a plaintext election must not widen the destination",
                grpc.key()
            );
        }
    }
}

#[test]
fn grants_refuse_non_loopback_destinations() {
    for address in ["192.0.2.1:1", "0.0.0.0:1", "[::]:1", "[2001:db8::1]:1"] {
        let address: SocketAddr = address.parse().expect("socket address");
        assert_eq!(
            LoopbackGrant::new(address, DEADLINE).err(),
            Some(GrantError::NotLoopback(address))
        );
    }
    assert!(LoopbackGrant::new("127.0.0.2:1".parse().expect("socket address"), DEADLINE).is_ok());
}

#[derive(Clone, Copy, Debug)]
enum Entry {
    Text(&'static str, &'static str),
    Binary(&'static str, &'static [u8]),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Md {
    Accepted,
    Refused,
    /// Pending: either verdict stands.
    Either,
}

const METADATA: &[(&str, Entry, Md)] = &[
    (
        "MD-001",
        Entry::Text("authorization", "Bearer synthetic-token"),
        Md::Accepted,
    ),
    ("MD-002", Entry::Text("x-trace-id", "abc-123"), Md::Accepted),
    ("MD-003", Entry::Text("a.b_c-d0", "v"), Md::Accepted),
    (
        "MD-004",
        Entry::Binary("trace-bin", &[0x00, 0xff]),
        Md::Accepted,
    ),
    ("MD-005", Entry::Text("x-note", "a b ~"), Md::Accepted),
    ("MD-101", Entry::Text("", "v"), Md::Refused),
    (
        "MD-102",
        Entry::Text("Authorization", "Bearer synthetic-token"),
        Md::Refused,
    ),
    ("MD-103", Entry::Text("grpc-foo", "v"), Md::Refused),
    ("MD-104", Entry::Text("grpc-timeout", "1S"), Md::Refused),
    ("MD-105", Entry::Text("x y", "v"), Md::Refused),
    ("MD-106", Entry::Text(":authority", "evil"), Md::Refused),
    ("MD-107", Entry::Text("x/y", "v"), Md::Refused),
    ("MD-108", Entry::Text("é", "v"), Md::Refused),
    ("MD-109", Entry::Text("x-note", "a\nb"), Md::Refused),
    ("MD-110", Entry::Text("x-note", "café"), Md::Refused),
    (
        "MD-111",
        Entry::Binary("x-note", &[0x00, 0xff]),
        Md::Refused,
    ),
    ("MD-112", Entry::Text("trace-bin", "text"), Md::Refused),
    (
        "X-MD-01",
        Entry::Binary("grpc-trace-bin", &[0x01]),
        Md::Refused,
    ),
    ("MD-201", Entry::Text("x-note", ""), Md::Either),
    (
        "MD-202",
        Entry::Text("content-type", "application/json"),
        Md::Either,
    ),
    ("MD-203", Entry::Text("te", "gzip"), Md::Either),
    ("MD-204", Entry::Text("connection", "close"), Md::Either),
];

#[test]
fn metadata_is_refused_never_normalized() {
    let mut incorrect = Vec::new();
    for &(id, entry, want) in METADATA {
        let base = grant("127.0.0.1:47013", false);
        let got = match entry {
            Entry::Text(key, value) => base.with_metadata(key, value),
            Entry::Binary(key, value) => base.with_binary_metadata(key, value),
        };
        let verdict = match &got {
            Ok(_) => Md::Accepted,
            Err(GrantError::Metadata(_)) => Md::Refused,
            Err(error) => {
                incorrect.push(format!("{id}: refused as {error:?}"));
                continue;
            }
        };
        match want {
            Md::Either => eprintln!("metadata: pending {id}: {verdict:?}"),
            _ if verdict != want => incorrect.push(format!(
                "{id} {entry:?}: expected {want:?}, got {verdict:?}"
            )),
            _ => {}
        }
    }
    assert!(
        incorrect.is_empty(),
        "incorrect metadata verdicts:\n{}",
        incorrect.join("\n")
    );

    // Credentials stay out of diagnostics.
    let grant = grant("127.0.0.1:47013", false)
        .with_metadata("authorization", "Bearer synthetic-token")
        .expect("MD-001");
    let shown = format!("{grant:?}");
    assert!(
        shown.contains("authorization") && !shown.contains("synthetic-token"),
        "{shown}"
    );
}
