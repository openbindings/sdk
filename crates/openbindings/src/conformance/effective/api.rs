//! Document assessment (OpenBindings §10) with supplied native resources (§7.6).
//!
//! [`Document::validate`] applies the same rules without supplied resources. No
//! lookup performs I/O. Each run owns independent evidence and typed indexes.
//! Supply external JSON Schemas separately when preparing an instance validator.
//!
//! ```
//! use openbindings::native_references::{assess, Entry, Limits, NativeResource};
//! let input = br#"{"openbindings":"0.2.0","operations":{"go":{"$ref":"urn:op"}}}"#;
//! let resources = vec![NativeResource::Present {
//!     uri: "urn:op".into(), bytes: br#"{"aliases":["run"]}"#.to_vec(),
//! }];
//! let result = assess(input, resources, Limits::default()).unwrap();
//! let proof = result.conformant().unwrap();
//! assert_eq!(proof.operation_identified_by("run").unwrap().key(), "go");
//! assert_eq!(proof.as_bytes(), &input[..]);
//! assert_eq!(proof.native_chain(Entry::Operation("go")).unwrap().sites().len(), 2);
//! ```
use super::*;
pub use crate::native::{Gap, RegistrationError, Stop, Violation};

/// A native resource supplied under an exact absolute URI without a fragment.
/// Omit a URI when its representation is unavailable.
pub enum NativeResource {
    /// An exact representation. Empty bytes and malformed JSON remain input evidence.
    Present {
        /// Exact address, including the query.
        uri: String,
        /// Original document bytes.
        bytes: Vec<u8>,
    },
    /// Positive evidence that no representation exists.
    Absent {
        /// Exact address whose absence is established.
        uri: String,
    },
}
impl NativeResource {
    fn uri(&self) -> &str {
        match self {
            Self::Present { uri, .. } | Self::Absent { uri } => uri,
        }
    }
}

/// Whole-set preflight. A vector of [`NativeResource`] converts directly.
pub enum NativeResources {
    /// Supplied resources in order. Repeated keys are configuration errors.
    Supplied(Vec<NativeResource>),
    /// The caller already declined this whole set on size grounds.
    /// All external lookups encounter [`Gap::ResourceLimit`].
    Limited,
}
impl From<Vec<NativeResource>> for NativeResources {
    fn from(value: Vec<NativeResource>) -> Self {
        Self::Supplied(value)
    }
}

/// Inclusive limits. Zero is valid. Input admission additionally applies
/// [`JsonLimits::default`] to each new JSON text. No limit proves invalidity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Limits {
    /// Supplied resources, including confirmed absences. Default 256.
    pub max_resources: usize,
    /// Total UTF-8 URI and representation bytes, excluding consumer. Default 32 MiB.
    /// Exceeding either supply limit declines the entire set before it is read.
    pub max_resource_bytes: usize,
    /// Total attempted native lookups. Default 65,536.
    pub max_hops: usize,
    /// Total decoded reference string bytes. Default 8 MiB.
    pub max_reference_bytes: usize,
    /// Total selected JSON token lengths plus defining URI bytes, including
    /// repeated selections. Default 128 MiB. Physical inputs and their
    /// inventories are independently bounded by input admission.
    pub max_work_bytes: usize,
    /// Maximum number of explanations. Default 4,096.
    pub max_findings: usize,
    /// Total URI and pointer text bytes in findings. Default 8 MiB.
    pub max_pointer_bytes: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_resources: 256,
            max_resource_bytes: 32 << 20,
            max_hops: 65536,
            max_reference_bytes: 8 << 20,
            max_work_bytes: 128 << 20,
            max_findings: MAX_FINDINGS,
            max_pointer_bytes: MAX_FINDING_POINTER_BYTES,
        }
    }
}

/// Refusals outside the assessment partition.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// The declared version is governed elsewhere.
    Version(VersionRefusal),
    /// A supplied URI is invalid or repeated.
    Registration(RegistrationError),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Version(v) => v.fmt(f),
            Self::Registration(RegistrationError::InvalidKey) => {
                f.write_str("expected an absolute native URI without a fragment")
            }
            Self::Registration(RegistrationError::RepeatedKey) => {
                f.write_str("duplicate native resource URI")
            }
        }
    }
}
impl std::error::Error for Error {}

/// An explanation with physical coordinates. The native URI is independent
/// of any JSON Schema retrieval address or identifier.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// A single proven or unresolved rule, if identifiable.
    pub rule: Option<&'static str>,
    /// The status of this particular observation.
    pub status: RuleStatus,
    /// Machine-readable reason.
    pub code: &'static str,
    /// Human-readable guidance.
    pub message: String,
    /// Exact physical address, or None for the consumer.
    pub uri: Option<String>,
    /// Physical source coordinates. Pointers with unpaired units are
    /// preserved here and replaced lossily in normal JSON serialization.
    pub location: Option<SourceLocation>,
    /// Failed keyword in the derived schema.
    pub keyword: Option<&'static str>,
    /// Keyword location in the derived schema.
    pub schema: Option<SchemaOrigin>,
    /// Fixed schema operands, independent of rejected values.
    pub details: Option<ValueProblemDetails>,
}

/// The assessment result. Completeness and diagnostic truncation are
/// independent of the verdict. See [`crate::APPLIED_SPEC_REVISION`] for the applied text.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Any proven failure wins over missing evidence.
    pub conclusion: Conformance,
    /// Status of OBI-01 through OBI-16.
    pub rules: BTreeMap<&'static str, RuleStatus>,
    /// All required evidence was available within processing limits.
    pub complete: bool,
    /// A joint impossibility was proved without assigning a particular rule.
    pub contradiction: bool,
    /// Retained explanations.
    pub findings: Vec<Finding>,
    /// At least one explanation did not fit.
    pub findings_truncated: bool,
}

/// An immutable assessment retaining its raw consumer even on parse failure.
#[derive(Clone)]
#[must_use]
pub struct Assessment {
    inner: Arc<Inner>,
}
struct Inner {
    report: Report,
    input: Input,
}
enum Input {
    Admitted(Arc<Effective>),
    Rejected(Box<[u8]>),
}
macro_rules! structural_debug {
    ($($ty:ty),*) => {$(impl fmt::Debug for $ty {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct(stringify!($ty)).finish_non_exhaustive()
        }
    })*};
}
structural_debug!(NativeResource, NativeResources, Finding, Report, Assessment);

/// Select an entry by consumer keys. A nested chain begins at the terminal operation.
#[derive(Clone, Copy)]
pub enum Entry<'a> {
    /// Operation key.
    Operation(&'a str),
    /// Source key.
    Source(&'a str),
    /// Binding key.
    Binding(&'a str),
    /// Dependency key.
    Dependency(&'a str),
    /// Operation key followed by example key.
    Example(&'a str, &'a str),
}

/// A per-use path borrowing an immutable snapshot.
pub struct Chain<'a>(&'a Selection);
structural_debug!(Entry<'_>, Chain<'_>);
impl<'a> Chain<'a> {
    /// Original occurrence followed by each inspected hop in order.
    /// None means the consumer. Each value retains its owner's exact source
    /// bytes and [`JsonValue::location`] from that physical document's root.
    pub fn sites(
        &self,
    ) -> impl ExactSizeIterator<Item = (Option<&'a str>, &'a JsonValue)> + use<'a> {
        self.0
            .path
            .iter()
            .map(|site| (site.uri.as_deref(), &site.value))
    }
    /// Selection failure, if any. A selected terminal may still fail conformance.
    pub fn stop(&self) -> Option<&'a Stop> {
        self.0.stop.as_ref()
    }
}
impl Effective {
    fn chain(&self, entry: Entry<'_>) -> Option<Chain<'_>> {
        let selection = match entry {
            Entry::Operation(k) => self.operations.get(k),
            Entry::Source(k) => self.sources.get(k),
            Entry::Binding(k) => self.bindings.get(k),
            Entry::Dependency(k) => self.dependencies.get(k),
            Entry::Example(op, k) => self.operations.get(op)?.operation.as_ref()?.examples.get(k),
        };
        selection.map(Chain)
    }
}
impl Assessment {
    fn model(&self) -> Option<&Arc<Effective>> {
        match &self.inner.input {
            Input::Admitted(m) => Some(m),
            Input::Rejected(_) => None,
        }
    }
    /// Borrow the immutable report.
    pub fn report(&self) -> &Report {
        &self.inner.report
    }
    /// The exact consumer bytes, even when parsing failed, as
    /// [`Document::as_bytes`] provides them.
    pub fn as_bytes(&self) -> std::borrow::Cow<'_, [u8]> {
        match &self.inner.input {
            Input::Admitted(m) => m.snapshot.consumer.as_bytes(),
            Input::Rejected(raw) => std::borrow::Cow::Borrowed(raw),
        }
    }
    /// Consumer if admitted. Ordinary validation on it has no supplied resources.
    pub fn document(&self) -> Option<&Document> {
        Some(&self.model()?.snapshot.consumer)
    }
    /// Retain the proof and all physical owners only after established conformance.
    pub fn conformant(&self) -> Option<ConformantDocument> {
        if self.report().conclusion != Conformance::Conformant {
            return None;
        }
        let model = self.model()?;
        Some(ConformantDocument {
            document: model.snapshot.consumer.clone(),
            effective: Some(model.clone()),
        })
    }
    /// Inspect even an incomplete chain. None means no such known entry.
    pub fn chain(&self, entry: Entry<'_>) -> Option<Chain<'_>> {
        self.model()?.chain(entry)
    }
}
impl ConformantDocument {
    /// True for proofs retaining native reference chains, including explicit assessments.
    pub fn retains_native_chains(&self) -> bool {
        self.effective.is_some()
    }
    /// Whether an actual native hop was used, including local and nested ones.
    /// Constant time. Opaque and JSON Schema references never count.
    pub fn uses_native_references(&self) -> bool {
        self.effective.as_ref().is_some_and(|model| model.used)
    }
    /// Inspect the retained native reference chain. Compact by-value proofs have none.
    pub fn native_chain(&self, entry: Entry<'_>) -> Option<Chain<'_>> {
        self.effective.as_ref()?.chain(entry)
    }
}

/// Check only whether native entry chains resolve from the opening document.
/// Shared by the Rust invocation boundary and the Wasm adapter for host-provided
/// routing views. No resource registration or lookup outside the document.
/// This does not validate the host's view or examine opaque data or schemas.
/// None means a local processing limit left the result unresolved.
#[doc(hidden)]
pub fn native_entries_self_contained(document: &Document) -> Option<bool> {
    let snapshot = Snapshot {
        consumer: document.clone(),
        resources: BTreeMap::new(),
        limited: false,
    };
    let Ok(entries) = snapshot.entries() else {
        return Some(false);
    };
    let limits = Limits::default();
    let mut budget = Budget {
        hops: limits.max_hops,
        reference_bytes: limits.max_reference_bytes,
    };
    let mut work = limits.max_work_bytes;
    let mut path = Vec::new();
    fn local<'a>(
        entry: native::Entry<'a>,
        budget: &mut Budget,
        work: &mut usize,
        path: &mut Vec<Origin<'a>>,
    ) -> Option<Option<native::Target<'a>>> {
        let trace = entry.resolve_bounded(budget, work, std::mem::take(path));
        *path = trace.path;
        match trace.result {
            Ok(target) => Some(Some(target)),
            Err(Stop::Invalid(_) | Stop::Incomplete(Gap::Unavailable)) => Some(None),
            Err(Stop::Incomplete(_)) => None,
        }
    }
    let mut resolve = |entry| local(entry, &mut budget, &mut work, &mut path);
    let mut adopted = std::collections::HashSet::new();
    for entry in entries {
        if !entry.may_require_path() {
            continue;
        }
        let Some(target) = resolve(entry)? else {
            return Some(false);
        };
        // Charge every operation selection. As in Walk::select, the
        // same physical operation in the same schema scope contributes
        // its own examples once, however many keys select it.
        if let Some(scope) = target.schema_scope() {
            let origin = target.origin();
            if !adopted.insert((origin.address(), backend::ref_id(origin.value), scope)) {
                continue;
            }
        }
        for example in target.examples() {
            if example.may_require_path() && resolve(example)?.is_none() {
                return Some(false);
            }
        }
    }
    Some(true)
}

// The Wasm adapter applies the same whole-set preflight to lengths before
// transferring a resource. Registration still checks the bytes it receives.
#[doc(hidden)]
pub mod supply {
    pub fn start(count: usize, max_resources: usize, max_bytes: usize) -> Option<usize> {
        (count <= max_resources).then_some(max_bytes)
    }

    pub fn charge(remaining: usize, bytes: usize) -> Option<usize> {
        remaining.checked_sub(bytes)
    }
}

impl NativeResources {
    fn preflight(self, limits: Limits) -> Self {
        if let Self::Supplied(items) = &self {
            let Some(mut remaining) =
                supply::start(items.len(), limits.max_resources, limits.max_resource_bytes)
            else {
                return Self::Limited;
            };
            for item in items {
                let bytes = match item {
                    NativeResource::Present { bytes, .. } => bytes.len(),
                    NativeResource::Absent { .. } => 0,
                };
                let Some(left) = supply::charge(remaining, item.uri().len())
                    .and_then(|n| supply::charge(n, bytes))
                else {
                    return Self::Limited;
                };
                remaining = left;
            }
        }
        self
    }
    fn register(self, consumer: Document) -> Result<Snapshot, Error> {
        let Self::Supplied(mut items) = self else {
            return Ok(Snapshot {
                consumer,
                limited: true,
                resources: BTreeMap::new(),
            });
        };
        let pairs = items.iter_mut().map(|item| {
            let value = match item {
                NativeResource::Present { bytes, .. } => native::Resource::Bytes(
                    std::mem::take(bytes).into_boxed_slice(),
                    OnceLock::new(),
                ),
                NativeResource::Absent { .. } => native::Resource::Absent,
            };
            (item.uri(), value)
        });
        Snapshot::new(consumer, pairs).map_err(Error::Registration)
    }
}

impl Assessment {
    fn new(input: Input, findings: Findings, conclusion: Conformance) -> Self {
        let report = Report {
            conclusion,
            rules: findings.evidence,
            complete: !findings.incomplete,
            contradiction: findings.contradiction,
            findings: findings.diagnostics,
            findings_truncated: findings.truncated,
        };
        Self {
            inner: Arc::new(Inner { input, report }),
        }
    }
}

/// Assess exact consumer bytes against an explicitly supplied resource set.
/// Failed consumer admission yields evidence and retains the input bytes.
/// The caller must bound the size of raw buffers it is willing to retain.
///
/// # Errors
/// Returns a version refusal or an invalid supplied URI. An over-budget
/// resource set is declined as a whole before it is read.
pub fn assess(
    bytes: &[u8],
    resources: impl Into<NativeResources>,
    limits: Limits,
) -> Result<Assessment, Error> {
    match Document::parse(bytes) {
        Ok(doc) => doc.assess(resources, limits),
        Err(error) => {
            let mut findings = Findings::new(limits);
            let limit = error.kind() == InputErrorKind::Limit;
            for status in findings.evidence.values_mut() {
                *status = if limit {
                    RuleStatus::Inconclusive
                } else {
                    RuleStatus::NotApplicable
                };
            }
            findings.input(None, &error);
            let conclusion = if limit {
                Conformance::Undetermined
            } else {
                Conformance::NonConformant
            };
            Ok(Assessment::new(
                Input::Rejected(bytes.into()),
                findings,
                conclusion,
            ))
        }
    }
}
impl Document {
    /// Assess this parsed consumer against a fresh snapshot of supplied resources.
    /// Never reads or replaces the ordinary validation cache.
    ///
    /// # Errors
    /// Returns a version refusal before selection or a supplied-URI error
    /// for an admitted set with invalid or repeated URI keys.
    pub fn assess(
        &self,
        resources: impl Into<NativeResources>,
        limits: Limits,
    ) -> Result<Assessment, Error> {
        if let Some(refusal) = version_refusal(self.value()) {
            return Err(Error::Version(refusal));
        }
        let snapshot = resources.into().preflight(limits).register(self.clone())?;
        let result = snapshot.assess_with(limits).map_err(Error::Version)?;
        let conclusion = result.conclusion();
        Ok(Assessment::new(
            Input::Admitted(result.model),
            result.findings,
            conclusion,
        ))
    }
}

impl Assessment {
    /// Estimate currently retained heap storage, including the report and
    /// any evidence owners shared with [`Self::conformant`]. Count shared
    /// snapshots once. This does not initialize caches or measure peak memory.
    pub fn retained_bytes(&self) -> usize {
        let report = self.report();
        let input = match &self.inner.input {
            Input::Admitted(model) => model.retained_bytes(),
            Input::Rejected(raw) => raw.len(),
        };
        input
            + size_of::<Inner>()
            + 2 * size_of::<usize>()
            + backend::btree_bytes(&report.rules)
            + backend::vec_bytes(&report.findings)
            + report
                .findings
                .iter()
                .map(crate::document::retained::physical_finding)
                .sum::<usize>()
    }
}
