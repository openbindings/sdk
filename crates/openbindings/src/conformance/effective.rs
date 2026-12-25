//! Shared assessment for direct and referenced entries. Supplied resources
//! do not consult or replace the ordinary consumer validation cache.
use super::*;
use crate::document::index::{Bindings, Namespace, NamespaceCache, Operations};
use crate::native::{self, Budget, Origin, Role, SchemaScope, Snapshot, Stop, Violation};
use fixed_schema::native::Shape;
use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::sync::OnceLock;

const NAME_MESSAGE: &str = "A name must be a nonempty string.";

pub mod api;
mod findings;
mod retained;
use findings::Findings;
#[cfg(test)]
mod tests;

struct Site {
    uri: Option<Arc<str>>,
    value: JsonValue,
}
impl From<Origin<'_>> for Site {
    fn from(origin: Origin<'_>) -> Self {
        Self {
            uri: origin.uri.cloned(),
            value: origin.value.to_owned(),
        }
    }
}

type Entries = BTreeMap<Arc<str>, Selection>;
struct Selection {
    path: Vec<Site>,
    stop: Option<Stop>,
    operation: Option<Arc<AdoptedOperation>>,
}
// The consumer key and the chain leading to a terminal are per use. The
// example map and scope belong to the terminal. Retain them once, otherwise
// many uses of a large catalog entry can multiply storage quadratically.
struct AdoptedOperation {
    embedding: Document,
    examples: Entries,
    example_index: NamespaceCache,
}
impl Selection {
    fn terminal(&self) -> &JsonValue {
        assert!(
            self.stop.is_none(),
            "only a complete selection supplies a typed entry"
        );
        &self.path.last().expect("entry occurrence").value
    }
}
fn namespace(entries: &Entries) -> Namespace {
    entries
        .iter()
        .map(|(k, entry)| (k.clone(), entry.terminal().clone()))
        .collect()
}

#[derive(Default)]
struct Indexes {
    operations: OnceLock<Operations>,
    bindings: OnceLock<Bindings>,
    sources: NamespaceCache,
    dependencies: NamespaceCache,
}

pub(crate) struct Effective {
    snapshot: Snapshot,
    used: bool,
    pub(crate) consumer_environment: Option<Document>,
    operations: Entries,
    sources: Entries,
    bindings: Entries,
    dependencies: Entries,
    indexes: Indexes,
}

impl fmt::Debug for Effective {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Effective").finish_non_exhaustive()
    }
}
impl Effective {
    fn optional(&self, name: &str, entries: &Entries) -> Option<Namespace> {
        self.snapshot
            .consumer
            .value()
            .get(name)
            .map(|_| namespace(entries))
    }
    pub(crate) fn operations(&self) -> &Operations {
        self.indexes
            .operations
            .get_or_init(|| Operations::from_entries(namespace(&self.operations)))
    }
    pub(crate) fn bindings(&self) -> &Bindings {
        self.indexes
            .bindings
            .get_or_init(|| Bindings::from_entries(self.optional("bindings", &self.bindings)))
    }
    pub(crate) fn sources(&self) -> Option<&Namespace> {
        self.indexes
            .sources
            .get_or_init(|| self.optional("sources", &self.sources))
            .as_ref()
    }
    pub(crate) fn dependencies(&self) -> Option<&Namespace> {
        self.indexes
            .dependencies
            .get_or_init(|| self.optional("dependencies", &self.dependencies))
            .as_ref()
    }
    pub(crate) fn examples(&self, operation: &str) -> Option<&Namespace> {
        let entry = &self.operations[operation];
        let operation = entry.operation.as_ref().expect("assessed operation");
        operation
            .example_index
            .get_or_init(|| {
                entry
                    .terminal()
                    .get("examples")
                    .map(|_| namespace(&operation.examples))
            })
            .as_ref()
    }
    pub(crate) fn operation_uri(&self, operation: &str) -> Option<Arc<str>> {
        self.operations[operation]
            .path
            .last()
            .expect("assessed operation")
            .uri
            .clone()
    }
    pub(crate) fn embedding(&self, operation: &str) -> &Document {
        &self.operations[operation]
            .operation
            .as_ref()
            .expect("assessed operation")
            .embedding
    }
}

pub(crate) struct Assessment<M = Arc<Effective>> {
    model: M,
    findings: Findings,
}
impl<M> Assessment<M> {
    pub(crate) fn conclusion(&self) -> Conformance {
        let evidence = &self.findings.evidence;
        if self.findings.contradiction || evidence.values().any(|e| *e == RuleStatus::Violated) {
            Conformance::NonConformant
        } else if self.findings.incomplete {
            Conformance::Undetermined
        } else {
            Conformance::Conformant
        }
    }
}
#[cfg(test)]
impl Assessment {
    pub(crate) fn conformant(&self) -> Option<ConformantDocument> {
        (self.conclusion() == Conformance::Conformant).then(|| ConformantDocument {
            document: self.model.snapshot.consumer.clone(),
            effective: Some(self.model.clone()),
        })
    }
}

// Project the same physical assessment onto the ordinary report. No
// supplied resources means that every inspected occurrence belongs to the consumer.
pub(crate) fn validate(
    document: &Document,
    limits: ValidationLimits,
) -> Result<DocumentValidation, VersionRefusal> {
    let snapshot = Snapshot {
        consumer: document.clone(),
        resources: BTreeMap::new(),
        limited: false,
    };
    let result = snapshot.run(
        false,
        api::Limits {
            max_findings: limits.max_findings,
            max_pointer_bytes: limits.max_pointer_bytes,
            ..Default::default()
        },
    )?;
    let conclusion = result.conclusion();
    let mut findings = Vec::with_capacity(result.findings.diagnostics.len());
    let mut observations = Vec::new();
    for f in result.findings.diagnostics {
        debug_assert!(f.uri.is_none());
        if let Some(rule) = f.rule {
            findings.push(Finding {
                rule,
                status: f.status,
                // Preserve the ordinary reader's code for fixed schema facts.
                code: if f.code == "expected-object" {
                    "schema-mismatch"
                } else {
                    f.code
                },
                message: f.message,
                location: f.location,
                keyword: f.keyword,
                schema: f.schema,
                details: f.details,
            });
        } else {
            observations.push(f);
        }
    }
    // A direct proof can use the document's lazy indexes and shared schema
    // environment. Only actual hops require ownership of the reference chains.
    let effective = (result.model.used && conclusion == Conformance::Conformant)
        .then(|| Arc::new(result.model));
    Ok(DocumentValidation {
        document: Some(document.clone()),
        effective,
        report: Arc::new(ValidationReport {
            release: APPLIED_SPEC_RELEASE,
            revision: APPLIED_SPEC_REVISION,
            conclusion,
            findings,
            observations,
            complete: !result.findings.incomplete,
            contradiction: result.findings.contradiction,
            rules: result.findings.evidence,
            findings_truncated: result.findings.truncated,
        }),
    })
}

struct Walk<'a> {
    consumer: &'a JsonValue,
    budget: Budget,
    work: usize,
    used: bool,
    path: Vec<Origin<'a>>,
    snapshot: &'a Snapshot,
    // Keys borrow their owners' strings, as compact as a borrowed &str.
    aliases: HashMap<Alias<'a>, usize>,
    unknown: HashMap<(Option<&'a str>, Pointer), Role>,
    environments: HashMap<(Option<&'a str>, Option<usize>), Document>,
    adopted: HashMap<(Option<&'a str>, usize, SchemaScope), Arc<AdoptedOperation>>,
    findings: Findings,
}
// An alias is any scalar string, and a native owner's byte-backed string reads
// as Base64 allocated per call. Key the exact string itself, which compares by
// logical text, rather than retaining that text.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Alias<'a>(JsonStringRef<'a>);
impl Hash for Alias<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Equal texts must write equal chunks, whatever their backing. Base64
        // of 48 octets is 64 bytes, so octet chunks end where text chunks do.
        let mut chunk = [0; 64];
        if let Some(mut octets) = self.0.json().native_octets() {
            while !octets.is_empty() {
                let n = backend::base64_prefix(octets, &mut chunk);
                state.write(&chunk[..n]);
                octets = &octets[octets.len().min(48)..];
            }
        } else if let Some(text) = self.0.as_str() {
            text.as_bytes().chunks(64).for_each(|c| state.write(c));
        }
    }
}
impl Snapshot {
    #[cfg(test)]
    pub(crate) fn assess(self, budget: Budget) -> Result<Assessment, VersionRefusal> {
        self.assess_with(api::Limits {
            max_hops: budget.hops,
            max_reference_bytes: budget.reference_bytes,
            ..Default::default()
        })
    }
    fn assess_with(self, limits: api::Limits) -> Result<Assessment, VersionRefusal> {
        let result = self.run(true, limits)?;
        Ok(Assessment {
            model: Arc::new(result.model),
            findings: result.findings,
        })
    }

    // Sharing is needed only when a caller keeps the selection model.
    fn run(
        self,
        request_paths: bool,
        limits: api::Limits,
    ) -> Result<Assessment<Effective>, VersionRefusal> {
        let consumer = self.consumer.value();
        if let Some(refusal) = version_refusal(consumer) {
            return Err(refusal);
        }
        let mut walk = Walk {
            consumer,
            budget: Budget {
                hops: limits.max_hops,
                reference_bytes: limits.max_reference_bytes,
            },
            work: limits.max_work_bytes,
            used: false,
            path: Vec::new(),
            snapshot: &self,
            aliases: HashMap::new(),
            unknown: HashMap::new(),
            environments: HashMap::new(),
            adopted: HashMap::new(),
            findings: Findings::new(limits),
        };
        let (mut operations, mut sources, mut bindings, mut dependencies) = (
            Entries::new(),
            Entries::new(),
            Entries::new(),
            Entries::new(),
        );
        let mut consumer_environment = None;
        let mut checks = walk.findings.checks(None);
        checks.json_evidence(consumer);
        if let Ok(entries) = self.entries() {
            checks.version(consumer);
            checks.entry_names(consumer, is_valid_name, NAME_MESSAGE);
            walk.findings.merge(None, checks);
            let root = Origin {
                uri: None,
                document: consumer,
                value: consumer.view(),
            };
            walk.findings.shape(Shape::Consumer, root);
            consumer_environment = Some(walk.environment(root, SchemaScope::Carrier));
            // Explicit chain queries require even one-site paths. The ordinary
            // reader only needs paths if a native reference might be selected.
            let retain_paths =
                request_paths || self.checked_entries().any(native::Entry::may_require_path);
            for entry in entries {
                if !retain_paths {
                    walk.select(entry, false);
                    continue;
                }
                let map = match entry.role {
                    Role::Operation => &mut operations,
                    Role::Source => &mut sources,
                    Role::Binding => &mut bindings,
                    Role::Dependency => &mut dependencies,
                    Role::Example => unreachable!("nested only"),
                };
                map.insert(Arc::from(entry.key), walk.select(entry, true));
            }
        } else {
            checks.not_applicable_after_json();
            walk.findings.merge(None, checks);
        }
        Ok(Assessment {
            findings: walk.findings.finish(),
            model: Effective {
                used: walk.used,
                snapshot: self,
                consumer_environment,
                operations,
                sources,
                bindings,
                dependencies,
                indexes: Indexes::default(),
            },
        })
    }
}

impl<'a> Walk<'a> {
    fn environment(&mut self, origin: Origin<'a>, scope: SchemaScope) -> Document {
        let isolated = (scope == SchemaScope::Operation).then_some(origin.value);
        let key = (origin.address(), isolated.map(backend::ref_id));
        self.environments
            .entry(key)
            .or_insert_with(|| {
                let doc = if origin.uri.is_none() && isolated.is_none() {
                    self.snapshot.consumer.clone()
                } else {
                    let doc = Document::from_json(origin.document.clone());
                    let index = inventory::SchemaIndex::native(doc.value(), isolated);
                    doc.inner
                        .schemas
                        .set(Arc::new(index))
                        .expect("fresh schema environment");
                    doc
                };
                let mut checks = self.findings.checks(origin.uri);
                checks.contained_schemas(&doc);
                self.findings.merge(origin.uri, checks);
                doc
            })
            .clone()
    }
    fn select(&mut self, entry: native::Entry<'a>, retain: bool) -> Selection {
        // Reuse scratch across entries. Only the selected proof paths are owned.
        let trace = entry.resolve_bounded(
            &mut self.budget,
            &mut self.work,
            std::mem::take(&mut self.path),
        );
        self.used |= trace.path.len() > 1;
        for &site in &trace.path {
            if site.value.get("$ref").is_some() {
                self.findings.shape(Shape::Reference, site);
            }
        }
        let mut selected = Selection {
            path: if retain {
                trace.path.iter().copied().map(Site::from).collect()
            } else {
                vec![]
            },
            stop: None,
            operation: None,
        };
        self.path = trace.path;
        match trace.result {
            Ok(target) => {
                let origin = target.origin();
                if !retain {
                    assert_eq!(self.path.len(), 1, "compact entries must be direct");
                    self.terminal(entry, origin);
                    // Direct operations use the already checked carrier.
                    for example in target.examples() {
                        self.select(example, false);
                    }
                } else if let Some(scope) = target.schema_scope() {
                    let key = (origin.address(), backend::ref_id(origin.value), scope);
                    if let Some(operation) = self.adopted.get(&key) {
                        // Every adopted alias counts again, even when we
                        // already checked this physical operation.
                        if let Some(alias) = origin
                            .value
                            .get("aliases")
                            .and_then(JsonRef::elements)
                            .and_then(|mut list| list.find(|value| value.as_str().is_some()))
                        {
                            self.findings.violation(
                                "OBI-05",
                                Origin {
                                    value: alias,
                                    ..origin
                                },
                            );
                        }
                        selected.operation = Some(operation.clone());
                    } else {
                        self.terminal(entry, origin);
                        let operation = Arc::new(AdoptedOperation {
                            embedding: self.environment(origin, scope),
                            examples: target
                                .examples()
                                .map(|example| (Arc::from(example.key), self.select(example, true)))
                                .collect(),
                            example_index: OnceLock::new(),
                        });
                        self.adopted.insert(key, operation.clone());
                        selected.operation = Some(operation);
                    }
                } else {
                    self.terminal(entry, origin);
                }
            }
            Err(stop) => {
                let last = *self.path.last().expect("entry");
                if matches!(stop, Stop::Incomplete(_)) {
                    self.unresolved(entry.role, last);
                }
                self.findings.stop(self.snapshot, entry.role, last, &stop);
                selected.stop = Some(stop);
            }
        }
        selected
    }
    fn terminal(&mut self, entry: native::Entry<'a>, origin: Origin<'a>) {
        let role = entry.role;
        // A successful consumer check already proved the schema of every
        // direct top-level entry. Selection proved this is the value arm
        // (no $ref). Even a one-site example may belong to an adopted
        // operation outside that consumer, so check it independently.
        if self.path.len() != 1
            || role == Role::Example
            || self.findings.evidence["OBI-02"] != RuleStatus::Met
        {
            self.findings.shape(entry_shape(role), origin);
        }
        let value = origin.value;
        if role == Role::Operation {
            // Every owner is a unique operation occurrence in this consumer,
            // even when two selections adopt the same physical terminal.
            let owner = backend::ref_id(entry.origin.value);
            for alias in value
                .get("aliases")
                .and_then(JsonRef::elements)
                .into_iter()
                .flatten()
            {
                let name = alias.as_str();
                if !name.as_deref().is_some_and(is_valid_name) {
                    self.findings.violation(
                        "OBI-04",
                        Origin {
                            value: alias,
                            ..origin
                        },
                    );
                }
                let Some(name) = name else { continue };
                let shadows = name != entry.key
                    && self
                        .consumer
                        .get("operations")
                        .and_then(|ops| ops.get(&name))
                        .is_some();
                let key = Alias(alias.as_string().expect("scalar text is a string"));
                if self
                    .aliases
                    .insert(key, owner)
                    .is_some_and(|first| first != owner)
                    || shadows
                {
                    self.findings.violation(
                        "OBI-05",
                        Origin {
                            value: alias,
                            ..origin
                        },
                    );
                }
            }
            for example in value
                .get("examples")
                .and_then(JsonRef::members)
                .into_iter()
                .flatten()
            {
                if !example.name.as_str().as_deref().is_some_and(is_valid_name) {
                    self.findings.violation(
                        "OBI-04",
                        Origin {
                            value: example.name,
                            ..origin
                        },
                    );
                }
            }
        }
        for &(field, map, rule) in relationships(role) {
            if let Some(reference) = value.get(field)
                && reference
                    .as_str()
                    .and_then(|name| self.consumer.get(map)?.get(&name))
                    .is_none()
            {
                self.findings.violation(
                    rule,
                    Origin {
                        value: reference,
                        ..origin
                    },
                );
            }
        }
    }
    fn unresolved(&mut self, role: Role, last: Origin<'a>) {
        for rule in ["OBI-01", "OBI-02", "OBI-15", "OBI-16"] {
            self.findings.update(rule, RuleStatus::Inconclusive);
        }
        if role == Role::Operation {
            for rule in [
                "OBI-04", "OBI-05", "OBI-09", "OBI-10", "OBI-11", "OBI-12", "OBI-13", "OBI-14",
            ] {
                self.findings.update(rule, RuleStatus::Inconclusive);
            }
        }
        for &(_, map, rule) in relationships(role) {
            self.findings.update(rule, RuleStatus::Inconclusive);
            if self
                .consumer
                .get(map)
                .and_then(JsonRef::members)
                .is_none_or(|mut m| m.next().is_none())
            {
                let (code, message) = if map == "sources" {
                    (
                        "empty-sources",
                        "No possible binding can name a source in this consumer.",
                    )
                } else {
                    (
                        "empty-operations",
                        "No possible supplied declaration can name an operation in this consumer.",
                    )
                };
                self.findings.impossible(code, message, last);
            }
        }
        // A lookup was attempted, so the reference is a fragment or an absolute
        // URI. Byte-backed text is Base64, which has neither '#' nor ':', so
        // this reference is always borrowed text.
        let Some(Cow::Borrowed(reference)) = last.value.get("$ref").unwrap().as_str() else {
            unreachable!("a looked-up reference has no byte backing")
        };
        let (key, pointer) = native::address(reference).expect("syntax precedes lookup");
        let uri = if key.is_empty() {
            last.address()
        } else {
            Some(key)
        };
        let unknown = (uri, pointer);
        if let Some(&other) = self.unknown.get(&unknown) {
            if other != role
                && !matches!(
                    (other, role),
                    (Role::Operation, Role::Example) | (Role::Example, Role::Operation)
                )
            {
                self.findings.impossible(
                    "incompatible-roles",
                    "The same physical target cannot satisfy all required object types.",
                    last,
                );
            }
        } else {
            self.unknown.insert(unknown, role);
        }
    }
}
fn entry_shape(role: Role) -> Shape {
    match role {
        Role::Operation => Shape::Operation,
        Role::Source => Shape::Source,
        Role::Binding => Shape::Binding,
        Role::Dependency => Shape::Dependency,
        Role::Example => Shape::Example,
    }
}
fn relationships(role: Role) -> &'static [(&'static str, &'static str, &'static str)] {
    match role {
        Role::Binding => &[
            ("operation", "operations", "OBI-06"),
            ("source", "sources", "OBI-07"),
        ],
        Role::Dependency => &[("operation", "operations", "OBI-08")],
        _ => &[],
    }
}

#[cfg(feature = "native-qualification")]
#[doc(hidden)]
pub mod qualification;
