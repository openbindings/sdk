//! Source pull for the prototype kind, through the SDK's [`SourcePuller`].
//!
//! A source with a schema is read as it is written, and nothing is dialed. A source
//! without one is read by Server Reflection, under this pull's own context, if the host
//! agrees. When the source has a schema and the tool asks for a comparison
//! ([`Puller::comparing`]), the server is only compared with it: the recorded schema stays
//! what bindings mean, and differences are notices.
//!
//! Author edits are kept. An operation or schema that reads otherwise than this puller
//! would write it is reported with a proposal, and nothing but new entries is added.
use std::{collections::BTreeSet, fmt, future::Future, pin::Pin};

use grpc_kind_trial::{
    Catalog, Change, DialAddress, Discovered, FieldChange, GrpcBinding, Names, PROTOTYPE_KIND,
    Reflected, Refusal, ResolveError, Shape, Side, Verdict,
};
use openbindings::{Binding, ConformantDocument, JsonValue, Operation};
use openbindings_schema_comparison::{
    ComparisonContext, ComparisonFailure, ComparisonLimits, SchemaInput, identical_with_references,
};
use openbindings_source_pull::{
    CancellationToken, ContextChallenge, ContextChallengeResult, PullFailure, PullOutcome,
    PullRequest, PullResult, SourcePuller,
};
use serde_json::{Map, Value, json};

use crate::{
    NOT_AGREED,
    context::{self, Host, Problem, Supplied},
    schema::{Projection, Schemas, Unstated, absent, comment, deprecated, reference},
};

/// What a server has for its tools and operators, and not something the service offers.
const INFRASTRUCTURE: [&str; 3] = [
    "grpc.health.v1.Health",
    "grpc.reflection.v1.ServerReflection",
    "grpc.reflection.v1alpha.ServerReflection",
];

/// Reads sources of the prototype kind within the host's limits.
pub struct Puller {
    host: Host,
    compares: bool,
}
impl Puller {
    /// Reflection goes only where `host` allows, and only if it agrees.
    pub fn new(host: Host) -> Self {
        Self {
            host,
            compares: false,
        }
    }
    /// Ask the server also when the source records a schema, to say where the two differ.
    #[must_use]
    pub fn comparing(mut self) -> Self {
        self.compares = true;
        self
    }
}

/// Why there is no report at all.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PullProblem {
    /// The source is of another kind.
    Kind(String),
    /// The source's data is not what the kind defines.
    SourceData(String),
    /// The pull's context cannot be used as it is; nothing was sent.
    Context(String),
    /// The key prefix is no text a key can begin with.
    KeyPrefix,
    /// The host does not allow the address or transport; nothing was sent.
    Refused(Refusal),
    /// The recorded schema cannot be read, or reflection gave none.
    Schema(ResolveError),
}
impl fmt::Display for PullProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kind(kind) => write!(f, "kind {kind:?} is not {PROTOTYPE_KIND:?}"),
            Self::SourceData(why) | Self::Context(why) => f.write_str(why),
            Self::KeyPrefix => f.write_str("the key prefix is not text"),
            Self::Refused(refusal) => write!(f, "{refusal}"),
            Self::Schema(error) => write!(f, "{error}"),
        }
    }
}
impl std::error::Error for PullProblem {}
impl From<Problem> for PullProblem {
    fn from(problem: Problem) -> Self {
        match problem {
            Problem::Context(why) => Self::Context(why),
            Problem::Refused(refusal) => Self::Refused(refusal),
        }
    }
}

impl SourcePuller for Puller {
    type Error = PullProblem;
    type Pull<'a> =
        Pin<Box<dyn Future<Output = Result<PullOutcome, PullFailure<PullProblem>>> + Send + 'a>>;

    fn handle_pull_source(&self, request: PullRequest, _: CancellationToken) -> Self::Pull<'_> {
        // The checked caller drops this future on cancellation, which ends reflection.
        Box::pin(async move {
            let read = self.read(&request).await;
            Ok(match read.map_err(PullFailure::Operational)? {
                Read::Needs(challenge) => PullOutcome::Challenge(
                    ContextChallengeResult::new(challenge).expect("a short challenge"),
                ),
                Read::Schema { recorded, server } => {
                    let report = Report::new(&request, recorded.as_ref(), server.as_ref());
                    PullOutcome::Pulled(report.map_err(PullFailure::Operational)?.write())
                }
            })
        })
    }
}

enum Read {
    Needs(ContextChallenge),
    Schema {
        /// What bindings mean, where the source has it.
        recorded: Option<Catalog>,
        /// The server's own: what bindings mean where none is recorded, and otherwise
        /// only something to compare with.
        server: Option<Reflected>,
    },
}

impl Puller {
    async fn read(&self, request: &PullRequest) -> Result<Read, PullProblem> {
        let source = request
            .interface()
            .source(request.source())
            .expect("the checked caller requires the source");
        if source.kind() != PROTOTYPE_KIND {
            return Err(PullProblem::Kind(source.kind().into_owned()));
        }
        let (location, content) = parts(source.data())?;
        let supplied = Supplied::read(request.context())?;
        let recorded = content.map(|content| Catalog::from_content(content.view()));
        let recorded = recorded.transpose().map_err(PullProblem::Schema)?;
        if recorded.is_some() && !self.compares {
            // Nothing is dialed, so nothing about the call matters.
            return Ok(Read::Schema {
                recorded,
                server: None,
            });
        }
        let (grant, target) = self.host.grant(&location, &supplied)?;
        if target.unsettled {
            return Ok(Read::Needs(context::challenge(&location)));
        }
        if !self.host.lets_reflect(&target).await {
            return Err(PullProblem::Schema(ResolveError::ReflectionNotAuthorized(
                NOT_AGREED,
            )));
        }
        let server = Catalog::reflect(&location, &grant.authorize_reflection()).await;
        let server = Some(server.map_err(PullProblem::Schema)?);
        Ok(Read::Schema { recorded, server })
    }
}

/// The source's location, and its schema when it holds one.
fn parts(data: Option<JsonValue>) -> Result<(DialAddress, Option<JsonValue>), PullProblem> {
    let wrong = |why: &str| PullProblem::SourceData(why.to_owned());
    let data = data.ok_or_else(|| wrong("the source has no data; gRPC needs a location"))?;
    let (mut location, mut content) = (None, None);
    let members = data.view().members();
    for member in members.ok_or_else(|| wrong("the source's data must be an object"))? {
        match member.name.as_str().as_deref() {
            Some("location") => location = member.value.as_str().map(|text| text.into_owned()),
            Some("content") => content = Some(member.value.to_owned()),
            Some(name) if name.starts_with("x-") => {}
            _ => {
                let why = format!("source data has no member {}", member.name.text());
                return Err(PullProblem::SourceData(why));
            }
        }
    }
    let location = location
        .ok_or_else(|| wrong("source data needs a location, such as \"grpc://127.0.0.1:50051\""))?;
    let location = DialAddress::parse(&location)
        .map_err(|error| PullProblem::Schema(ResolveError::Location(error)))?;
    Ok((location, content))
}

/// One method as this pull offers it.
struct Offer {
    method: Discovered,
    key: String,
    description: Option<String>,
    deprecated: bool,
    /// Members a response lacks when they hold their default.
    absent: Vec<String>,
    schemas: Result<Projection, Unstated>,
}

impl Offer {
    fn service(&self) -> &str {
        service(&self.method.selector)
    }
}

/// Whether an entry reads as this puller would write it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Judged {
    Same,
    Different,
    /// A comparison did not finish, or the difference is behind something not reported.
    Unknown,
}

struct Report<'a> {
    document: &'a ConformantDocument,
    source: &'a str,
    /// The server's schema, where the source records another.
    live: Option<&'a Reflected>,
    /// The server's schema, where it is the only one.
    only: Option<&'a Reflected>,
    offers: Vec<Offer>,
    /// The offered root: every schema any offered method needs.
    root: Value,
    /// Offered schemas that the document already has under the same key.
    held: Map<String, Value>,
    unfinished: BTreeSet<String>,
    differing: BTreeSet<String>,
    additions: Additions,
}

#[derive(Default)]
struct Additions {
    operations: Map<String, Value>,
    bindings: Map<String, Value>,
    /// Keys of schemas an addition or a proposal needs.
    needed: BTreeSet<String>,
    added: Vec<Value>,
    existing: Vec<Value>,
    omitted: Vec<Value>,
}

impl<'a> Report<'a> {
    fn new(
        request: &'a PullRequest,
        recorded: Option<&Catalog>,
        server: Option<&'a Reflected>,
    ) -> Result<Self, PullProblem> {
        let (live, only) = match recorded {
            Some(_) => (server, None),
            None => (None, server),
        };
        let schema = recorded.or(server.map(|server| &server.catalog));
        let schema = schema.expect("a source without a schema was read from its server");
        let prefix = match request.key_prefix() {
            Some(prefix) => prefix.as_str().ok_or(PullProblem::KeyPrefix)?,
            None => "".into(),
        };
        let mut schemas = Schemas::new(&prefix);
        let mut offers = Vec::new();
        for method in schema.methods() {
            let key = format!("{prefix}{}", method.selector.replace('/', "."));
            let descriptor = schema.descriptor(&method.selector);
            let descriptor = descriptor.map_err(PullProblem::Schema)?;
            let projection = match &method.range {
                Ok(()) => schemas.project(&descriptor),
                Err(error) => Err(Unstated {
                    code: "schema-not-covered",
                    message: error.to_string(),
                }),
            };
            offers.push(Offer {
                method,
                key,
                description: comment(&descriptor),
                deprecated: deprecated(&descriptor),
                absent: absent(&descriptor),
                schemas: projection,
            });
        }
        // Only what some offered method needs: a method refused half way may have
        // written schemas nobody uses.
        let mut offered = schemas.all();
        let used: BTreeSet<&String> = offers
            .iter()
            .filter_map(|offer| offer.schemas.as_ref().ok())
            .flat_map(|schemas| &schemas.needs)
            .collect();
        offered.retain(|key, _| used.contains(key));
        let document = request.interface();
        let has = |key: &str| {
            let schemas = document.value().get("schemas");
            schemas.is_some_and(|schemas| schemas.get(key).is_some())
        };
        let held = offered.iter().filter(|(key, _)| has(key));
        let held = held.map(|(k, v)| (k.clone(), v.clone())).collect();
        Ok(Self {
            document,
            source: request.source(),
            live,
            only,
            offers,
            // Written as an OBI: only there is an entry of `schemas` a schema that a
            // reference can reach. A comparison with any other root never finishes.
            root: json!({"openbindings": "0.2.0", "operations": {}, "schemas": offered}),
            held,
            unfinished: BTreeSet::new(),
            differing: BTreeSet::new(),
            additions: Additions::default(),
        })
    }

    fn write(mut self) -> PullResult {
        self.schemas();
        let mut bound = BTreeSet::new();
        for binding in self.document.bindings().unwrap_or_default() {
            if binding.source_key() == self.source {
                bound.extend(selector(&binding));
                let row = self.existing(&binding);
                self.additions.existing.push(row);
            }
        }
        for offer in std::mem::take(&mut self.offers) {
            // A file can declare a service that this server does not serve.
            let served = self
                .only
                .is_none_or(|server| server.described.iter().any(|s| s == offer.service()));
            if served && !bound.contains(&offer.method.selector) {
                self.offer(&offer);
            }
            self.offers.push(offer);
        }
        for service in self.undescribed() {
            self.additions.omitted.push(json!({
                "status": "invalid",
                "reasonCode": "service-not-described",
                "message": format!("The server lists {service} and has no schema for it."),
                "details": {"service": service},
            }));
        }
        if let Some(row) = self.unrecorded() {
            self.additions.existing.push(row);
        }
        self.finish()
    }

    fn undescribed(&self) -> &'a [String] {
        self.only.map_or(&[], |server| &server.undescribed)
    }

    /// A row for each offered schema the document already has.
    fn schemas(&mut self) {
        for (key, offered) in &self.held.clone() {
            let existing = self.document.value().get("schemas");
            let existing = existing.and_then(|schemas| schemas.get(key));
            let existing = existing.expect("held by the document").to_owned();
            let whole = ComparisonContext::new(self.document.value().to_owned());
            let judged = self.judge(Some(offered), Some(&whole.schema(existing)));
            let mut row = json!({"schema": key});
            match judged {
                Judged::Same => row["status"] = json!("current"),
                Judged::Different => {
                    self.differing.insert(key.clone());
                    self.need_reached_by(offered);
                    row["status"] = json!("stale");
                    row["change"] = json!("dangerous");
                    row["reasonCode"] = json!("schema-differs");
                    row["message"] =
                        json!("The document's schema is not the one this message type gives.");
                    row["proposal"] = json!({"schema": offered});
                }
                Judged::Unknown => {
                    self.unfinished.insert(key.clone());
                    unassessed(&mut row, "comparison-unfinished", UNFINISHED);
                }
            }
            self.additions.existing.push(row);
        }
    }

    fn judge(&self, offered: Option<&Value>, existing: Option<&SchemaInput>) -> Judged {
        let root = ComparisonContext::new(exact(&self.root));
        let offered = offered.map(|schema| root.schema(exact(schema)));
        let accounted: BTreeSet<String> = self.held.keys().map(|key| reference(key)).collect();
        let limits = ComparisonLimits::default();
        let compare = |followed: bool| -> Result<bool, ComparisonFailure> {
            identical_with_references(
                offered.as_ref(),
                existing,
                &|at| !followed || at.base().is_none() && accounted.contains(at.spelling()),
                &limits,
            )
        };
        match compare(true) {
            Ok(true) => Judged::Same,
            Ok(false) => match compare(false) {
                Ok(false) => Judged::Different,
                _ => Judged::Unknown,
            },
            Err(_) => Judged::Unknown,
        }
    }

    /// Input and output of an operation against a projection.
    fn slots(&self, operation: &Operation, offered: &Projection) -> [Judged; 2] {
        let input = operation.input().as_ref().map(SchemaInput::from);
        let output = operation.output().as_ref().map(SchemaInput::from);
        [
            self.judge(Some(&offered.input), input.as_ref()),
            self.judge(Some(&offered.output), output.as_ref()),
        ]
    }

    /// One binding the document already has for this source.
    fn existing(&mut self, binding: &Binding) -> Value {
        let mut row = json!({"binding": binding.key()});
        let Some(selector) = selector(binding) else {
            unassessed(
                &mut row,
                "no-selector",
                "The binding's data has no selector. It takes one of the form package.Service/Method.",
            );
            return row;
        };
        let Some(at) = self
            .offers
            .iter()
            .position(|o| o.method.selector == selector)
        else {
            let service = service(&selector);
            if self.undescribed().iter().any(|name| name == service) {
                let why = format!("The server lists {service} and has no schema for it.");
                unassessed(&mut row, "service-not-described", &why);
                return row;
            }
            row["status"] = json!("unmatched");
            row["reasonCode"] = json!("no-such-method");
            row["message"] = json!(format!("The schema declares no method {selector}."));
            return row;
        };
        let (projection, deprecated) =
            (self.offers[at].schemas.clone(), self.offers[at].deprecated);
        match projection {
            Err(unstated) => unassessed(&mut row, unstated.code, &unstated.message),
            Ok(offered) => {
                let operation = binding.operation();
                let data = binding.data().is_some_and(|data| {
                    data.semantic_eq(&exact(&json!({"selector": selector}))) == Some(true)
                });
                let slots = self.slots(&operation, &offered);
                let mut proposal = Map::new();
                if !data {
                    proposal.insert("data".into(), json!({"selector": selector}));
                }
                for (name, judged, schema) in [
                    ("input", slots[0], &offered.input),
                    ("output", slots[1], &offered.output),
                ] {
                    if judged == Judged::Different {
                        self.need_reached_by(schema);
                        proposal.insert(name.into(), schema.clone());
                    }
                }
                if !proposal.is_empty() {
                    row["status"] = json!("stale");
                    row["change"] = json!("dangerous");
                    row["reasonCode"] = json!("operation-differs");
                    row["message"] = json!(
                        "The operation reads otherwise than the method's messages. Applying the proposal overwrites it."
                    );
                    row["proposal"] = proposal.into();
                } else if slots.contains(&Judged::Unknown) {
                    unassessed(&mut row, "comparison-unfinished", UNFINISHED);
                } else {
                    row["status"] = json!("current");
                }
            }
        }
        let mut notices = Vec::new();
        if deprecated {
            notices.push(deprecation());
        }
        notices.extend(self.live.and_then(|live| drift(binding, &live.catalog)));
        if !notices.is_empty() {
            row["notices"] = json!(notices);
        }
        row
    }

    /// One method that no binding of this source names.
    fn offer(&mut self, offer: &Offer) {
        let selector = &offer.method.selector;
        let taken = self.document.operation_identified_by(&offer.key);
        let mut row = json!({
            "item": format!("operations/{}", offer.key),
            "details": {"selector": selector},
        });
        let mut omit = |status: &str, code: &str, message: &str| {
            row["status"] = json!(status);
            row["reasonCode"] = json!(code);
            row["message"] = json!(message);
            if let (Some(taken), None) = (&taken, row.get("existing")) {
                row["existing"] = json!(format!("operations/{}", token(taken.key())));
            }
            row.clone()
        };
        if INFRASTRUCTURE.contains(&offer.service()) {
            let mut row = omit(
                "excluded",
                "infrastructure-service",
                "This service is for tools and operators. Bind it by hand if you need it.",
            );
            row["rule"] = json!("openbindings.grpc section 12, Pull");
            return self.additions.omitted.push(row);
        }
        let offered = match &offer.schemas {
            Ok(offered) => offered,
            Err(unstated) => {
                let row = omit(
                    "implementation-unsupported",
                    unstated.code,
                    &unstated.message,
                );
                return self.additions.omitted.push(row);
            }
        };
        if let Some(key) = offered
            .needs
            .iter()
            .find(|key| self.unfinished.contains(*key))
        {
            let why = format!("The document's schema {key} could not be compared.");
            let row = omit("implementation-unsupported", "comparison-unfinished", &why);
            return self.additions.omitted.push(row);
        }
        if let Some(key) = offered
            .needs
            .iter()
            .find(|key| self.differing.contains(*key))
        {
            row["status"] = json!("conflict");
            row["reasonCode"] = json!("schema-differs");
            row["message"] =
                json!("The document has another schema under a key this method needs.");
            row["existing"] = json!(format!("schemas/{}", token(key)));
            row["offered"] = self.held[key].clone();
            return self.additions.omitted.push(row);
        }
        let binding = format!("{}.{}", offer.key, self.source);
        if self.document.binding(&binding).is_some() {
            let why = format!("The document already has a binding {binding}.");
            let row = omit("implementation-unsupported", "binding-key-taken", &why);
            return self.additions.omitted.push(row);
        }
        let mut added = json!({"binding": binding});
        let operation = match &taken {
            None => {
                let mut operation = json!({"input": offered.input, "output": offered.output});
                if let Some(description) = &offer.description {
                    operation["description"] = json!(description);
                }
                self.additions
                    .operations
                    .insert(offer.key.clone(), operation);
                self.need_reached_by(&offered.input);
                self.need_reached_by(&offered.output);
                offer.key.clone()
            }
            Some(taken) => match self.slots(taken, offered) {
                [Judged::Same, Judged::Same] => {
                    added["reused"] = json!(true);
                    taken.key().to_owned()
                }
                slots if slots.contains(&Judged::Unknown) => {
                    let row = omit(
                        "implementation-unsupported",
                        "comparison-unfinished",
                        UNFINISHED,
                    );
                    return self.additions.omitted.push(row);
                }
                _ => {
                    let mut row = omit(
                        "conflict",
                        "operation-differs",
                        "An operation of this name has another input or output.",
                    );
                    row["offered"] = json!({"input": offered.input, "output": offered.output});
                    return self.additions.omitted.push(row);
                }
            },
        };
        added["operation"] = json!(operation);
        if !offered.losses.is_empty() {
            added["lossy"] = losses(offered);
        }
        let mut notices = Vec::new();
        notices.extend(interaction(offer.method.shape));
        if offer.deprecated {
            notices.push(deprecation());
        }
        if !offer.absent.is_empty() {
            notices.push(json!({
                "code": "grpc.absent-at-default",
                "message": format!(
                    "A response leaves these out when they are zero, empty or false: {}.",
                    offer.absent.join(", ")
                ),
                "details": {"members": offer.absent},
            }));
        }
        if !notices.is_empty() {
            added["notices"] = json!(notices);
        }
        self.additions.added.push(added);
        self.additions.bindings.insert(
            binding,
            json!({
                "operation": operation,
                "source": self.source,
                "data": {"selector": selector},
            }),
        );
    }

    /// Methods the server lists and the recorded schema does not.
    fn unrecorded(&self) -> Option<Value> {
        let live = self.live?;
        let recorded: BTreeSet<&str> = self
            .offers
            .iter()
            .map(|offer| offer.method.selector.as_str())
            .collect();
        let new: Vec<String> = live
            .catalog
            .methods()
            .into_iter()
            .map(|method| method.selector)
            .filter(|selector| live.described.iter().any(|name| name == service(selector)))
            .filter(|selector| !recorded.contains(selector.as_str()))
            .filter(|selector| !INFRASTRUCTURE.contains(&service(selector)))
            .collect();
        (!new.is_empty()).then(|| {
            json!({"source": self.source, "status": "current", "notices": [{
                "code": "grpc.methods-not-recorded",
                "message": format!(
                    "The server also has {}. The source's schema does not, so nothing can bind to it until the schema is replaced.",
                    new.join(", ")
                ),
                "details": {"selectors": new},
            }]})
        })
    }

    /// Marks the new schemas that `schema` reaches as needed.
    fn need_reached_by(&mut self, schema: &Value) {
        let mut pending = vec![schema.clone()];
        while let Some(value) = pending.pop() {
            match value {
                Value::Object(members) => {
                    if let Some(Value::String(target)) = members.get("$ref") {
                        let offered = self.root["schemas"].as_object().expect("built here");
                        let named = offered.iter().find(|(key, _)| reference(key) == *target);
                        if let Some((key, schema)) = named
                            && !self.held.contains_key(key)
                            && self.additions.needed.insert(key.clone())
                        {
                            pending.push(schema.clone());
                        }
                    }
                    pending.extend(members.into_iter().map(|(_, value)| value));
                }
                Value::Array(values) => pending.extend(values),
                _ => {}
            }
        }
    }

    /// An empty section is left out: adding one would edit the document.
    fn finish(self) -> PullResult {
        let undescribed = self.undescribed();
        let Additions {
            operations,
            bindings,
            needed,
            added,
            existing,
            omitted,
        } = self.additions;
        let offered = self.root["schemas"].as_object().expect("built here");
        let schemas: Map<String, Value> = needed
            .iter()
            .map(|key| (key.clone(), offered[key].clone()))
            .collect();
        let mut additions = Map::new();
        for (section, entries) in [
            ("operations", operations),
            ("schemas", schemas),
            ("bindings", bindings),
        ] {
            if !entries.is_empty() {
                additions.insert(section.into(), entries.into());
            }
        }
        let mut report = json!({
            "exhaustive": undescribed.is_empty(),
            "added": added,
            "existing": existing,
            "omitted": omitted,
        });
        if !undescribed.is_empty() {
            report["limitation"] = json!({
                "code": "grpc.services-not-described",
                "message": format!(
                    "The server lists {} without a schema, so their methods are not known.",
                    undescribed.join(", ")
                ),
                "details": {"services": undescribed},
            });
        }
        let result = json!({"additions": additions, "report": report});
        PullResult::from_json(exact(&result)).expect("a report in the interface's shape")
    }
}

const UNFINISHED: &str = "The document's schemas could not be compared with the method's messages.";

fn unassessed(row: &mut Value, code: &str, message: &str) {
    row["status"] = json!("unassessed");
    row["reasonCode"] = json!(code);
    row["message"] = json!(message);
}

fn selector(binding: &Binding) -> Option<String> {
    let data = binding.data()?;
    Some(data.get("selector")?.as_str()?.into_owned())
}

fn service(selector: &str) -> &str {
    selector.split('/').next().unwrap_or_default()
}

/// A key inside a label that names an input location.
fn token(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

fn exact(value: &Value) -> JsonValue {
    JsonValue::parse(value.to_string()).expect("serde_json writes JSON")
}

/// One row for each kind of loss, naming the fields.
fn losses(offered: &Projection) -> Value {
    let codes: BTreeSet<&str> = offered.losses.iter().map(|loss| loss.code).collect();
    let rows = codes.into_iter().map(|code| {
        let subjects = offered.losses.iter().filter(|loss| loss.code == code);
        let subjects: Vec<&str> = subjects.map(|loss| loss.subject.as_str()).collect();
        let what = match code {
            "any-payload" => "The schema does not say which messages an Any can hold",
            "base64-text" => "The schema does not require bytes to be base64",
            "integer-text" => {
                "64-bit integers are strings, and the schema does not limit their text"
            }
            "json-name-shared" => {
                "An earlier field has the same JSON name, so no input can set either by it"
            }
            "map-key-form" => "The schema does not limit the text of map keys",
            "oneof-exclusivity" => {
                "The schema does not say that only one field of a oneof can be set"
            }
            _ => "The schema does not state the required text of a well-known type",
        };
        json!({
            "reasonCode": code,
            "message": format!("{what}: {}.", subjects.join(", ")),
        })
    });
    rows.collect()
}

fn deprecation() -> Value {
    json!({"code": "grpc.deprecated", "message": "The .proto file marks this method deprecated."})
}

/// The operation has nowhere to say it, so an author learns it here.
fn interaction(shape: Shape) -> Option<Value> {
    let (code, message) = match shape {
        Shape::Unary => return None,
        Shape::ServerStreaming => (
            "grpc.server-streaming",
            "The method takes one input value and gives any number of output values.",
        ),
        Shape::ClientStreaming => (
            "grpc.client-streaming",
            "The method takes any number of input values and gives one output value after the last.",
        ),
        Shape::Bidirectional => (
            "grpc.bidirectional-streaming",
            "The method takes and gives any number of values, in both directions at once.",
        ),
    };
    Some(json!({"code": code, "message": message}))
}

/// What the server declares now, against what the binding means.
fn drift(binding: &Binding, live: &Catalog) -> Option<Value> {
    let pinned = GrpcBinding::resolve(binding).ok()?;
    let drift = live.compare(&pinned);
    match drift.verdict {
        Verdict::Unchanged => None,
        Verdict::Removed { same_signature } => Some(json!({
            "code": "grpc.method-gone",
            "message": format!("The server no longer has {}.", drift.selector),
            "details": {"sameSignature": same_signature},
        })),
        Verdict::Changed(changes) => {
            // A server that reads the bytes differently is worse than a renamed field,
            // and no schema of the operation shows it.
            let code = if changes.iter().any(Change::wire_visible) {
                "grpc.wire-drift"
            } else {
                "grpc.name-drift"
            };
            let said: Vec<String> = changes.iter().map(described).collect();
            Some(json!({
                "code": code,
                "message": format!(
                    "The server's {} is not the recorded one: {}. Calls still use the recorded schema.",
                    drift.selector,
                    said.join("; ")
                ),
            }))
        }
        _ => Some(json!({
            "code": "grpc.drift",
            "message": format!("The server's {} differs.", drift.selector),
        })),
    }
}

fn described(change: &Change) -> String {
    let side = |side: &Side| match side {
        Side::Request => "request",
        Side::Response => "response",
    };
    match change {
        Change::Shape { pinned, candidate } => {
            format!("it was {pinned:?} and is {candidate:?}")
        }
        Change::MessageRenamed {
            pinned, candidate, ..
        }
        | Change::EnumRenamed {
            pinned, candidate, ..
        } => format!("{pinned} is now {candidate}"),
        Change::Field {
            side: at,
            message,
            change,
        }
        | Change::Extension {
            side: at,
            message,
            change,
        } => format!("{} {message}: {}", side(at), field(change)),
        Change::Value {
            side: at,
            enumeration,
            change,
        } => format!("{} {enumeration}: {}", side(at), field(change)),
        Change::AnyPayload {
            message,
            pinned_only,
            ..
        } => {
            let who = if *pinned_only {
                "recorded schema"
            } else {
                "server"
            };
            format!("only the {who} declares {message} for Any values")
        }
        Change::OutOfRange(error) => error.to_string(),
        other => format!("{other:?}"),
    }
}

fn field(change: &FieldChange) -> String {
    let named = |names: &Names| names.name.clone();
    match change {
        FieldChange::Renamed {
            number,
            pinned,
            candidate,
        } => format!("{} = {number} is now {}", named(pinned), named(candidate)),
        FieldChange::Renumbered {
            name,
            pinned,
            candidate,
        } => format!("{name} was number {pinned} and is {candidate}"),
        FieldChange::Regrouped { name, .. } => format!("{name} is in another oneof"),
        FieldChange::Retyped {
            name,
            pinned,
            candidate,
            ..
        } => format!("{name} was {pinned} and is {candidate}"),
        FieldChange::Removed { number, name } => format!("{name} = {number} is gone"),
        FieldChange::Added { number, name } => format!("{name} = {number} is new"),
        other => format!("{other:?}"),
    }
}
