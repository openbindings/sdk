//! Rule evidence is independent of both diagnostic budgets. Reserve the
//! physical URI and pointer before copying either into an explanation.
use super::*;
use native::Gap;

pub(super) struct Findings {
    pub(super) evidence: BTreeMap<&'static str, RuleStatus>,
    pub(super) contradiction: bool,
    pub(super) incomplete: bool,
    remaining: ValidationLimits,
    // Coordinate lookup scans each source prefix once, after all role checks.
    pending: Vec<(usize, JsonValue)>,
    // Reuse the overflow table across roles on the same physical document.
    sizes: HashMap<Option<Arc<str>>, backend::LocationPointerSizes>,
    // Remember only failed shapes with retained guidance, keyed by physical
    // occurrence and role. Each assessment has its own immutable sources.
    reported: std::collections::HashSet<(Option<Arc<str>>, usize, usize)>,
    pub(super) diagnostics: Vec<api::Finding>,
    pub(super) truncated: bool,
}

impl Findings {
    pub(super) fn new(limits: api::Limits) -> Self {
        Self {
            evidence: DOCUMENT_RULES
                .into_iter()
                .map(|id| (id, RuleStatus::Met))
                .collect(),
            contradiction: false,
            incomplete: false,
            remaining: ValidationLimits {
                max_findings: limits.max_findings,
                max_pointer_bytes: limits.max_pointer_bytes,
            },
            pending: Vec::new(),
            sizes: HashMap::new(),
            reported: Default::default(),
            diagnostics: vec![],
            truncated: false,
        }
    }
    pub(super) fn finish(mut self) -> Self {
        let pending = std::mem::take(&mut self.pending);
        self.sizes = HashMap::new();
        self.reported = Default::default();
        let nodes: Vec<_> = pending.iter().map(|(_, value)| value.view()).collect();
        for ((index, _), location) in pending.iter().zip(backend::locations(&nodes)) {
            self.diagnostics[*index].location = Some(location);
        }
        self
    }
    pub(super) fn update(&mut self, rule: &'static str, status: RuleStatus) {
        self.incomplete |= status == RuleStatus::Inconclusive;
        let current = self.evidence.get_mut(rule).expect("draft rule");
        if status == RuleStatus::Violated
            || (*current == RuleStatus::Met && status != RuleStatus::Met)
        {
            *current = status;
        }
    }
    fn reserve(&mut self, uri: Option<&str>, site: Option<Origin<'_>>) -> bool {
        let allowance = &mut self.remaining;
        if allowance.max_findings > 0
            && let Some(left) = allowance
                .max_pointer_bytes
                .checked_sub(uri.map_or(0, str::len))
            && let Some(size) = site.map_or(Some(0), |at| {
                let key = at.uri.cloned();
                if let Some(sizes) = self.sizes.get(&key) {
                    return sizes.size(at.value, left);
                }
                let size = backend::location_pointer_size(at.value, left);
                if size.is_none() {
                    self.sizes.insert(
                        key,
                        backend::LocationPointerSizes::new(
                            at.value,
                            allowance.max_pointer_bytes.saturating_add(1),
                        ),
                    );
                }
                size
            })
        {
            allowance.max_findings -= 1;
            allowance.max_pointer_bytes = left - size;
            return true;
        }
        self.truncated = true;
        false
    }
    fn at(
        &mut self,
        rule: Option<&'static str>,
        status: RuleStatus,
        code: &'static str,
        message: &'static str,
        site: Origin<'_>,
    ) {
        if let Some(rule) = rule {
            self.update(rule, status);
        }
        if self.reserve(site.address(), Some(site)) {
            self.pending
                .push((self.diagnostics.len(), site.value.to_owned()));
            self.diagnostics.push(api::Finding {
                rule,
                status,
                code,
                message: message.into(),
                uri: site.address().map(str::to_owned),
                keyword: None,
                schema: None,
                details: None,
                location: None,
            });
        }
    }
    pub(super) fn violation(&mut self, rule: &'static str, site: Origin<'_>) {
        let (code, message) = match rule {
            "OBI-04" => ("name-grammar", NAME_MESSAGE),
            "OBI-05" => (
                "duplicate-operation-name",
                "An identifier cannot identify different operations in the consumer.",
            ),
            "OBI-06" | "OBI-08" => (
                "unknown-operation",
                "Expected an operation key in the consumer.",
            ),
            "OBI-07" => ("unknown-source", "Expected a source key in the consumer."),
            _ => unreachable!("entry rules"),
        };
        self.at(Some(rule), RuleStatus::Violated, code, message, site);
    }
    pub(super) fn impossible(
        &mut self,
        code: &'static str,
        message: &'static str,
        site: Origin<'_>,
    ) {
        self.contradiction = true;
        self.at(None, RuleStatus::Violated, code, message, site);
    }
    pub(super) fn checks<'a>(&mut self, uri: Option<&Arc<str>>) -> Checks<'a> {
        let mut checks = Checks::with_limits(self.remaining);
        checks.pointer_sizes = self.sizes.remove(&uri.cloned());
        checks
    }
    pub(super) fn merge(&mut self, uri: Option<&Arc<str>>, mut checks: Checks<'_>) {
        // Checks accounts for pointers within its own arena. The remaining
        // allowance also has to cover each retained physical address.
        self.remaining.max_pointer_bytes = checks.pointer_bytes;
        if let Some(sizes) = checks.pointer_sizes.take() {
            self.sizes.insert(uri.cloned(), sizes);
        }
        for (rule, status) in DOCUMENT_RULES.into_iter().zip(checks.evidence) {
            self.update(rule, status);
        }
        self.truncated |= checks.truncated;
        let uri = uri.map(AsRef::as_ref);
        if self.diagnostics.is_empty() {
            self.diagnostics.reserve_exact(checks.findings.len());
            self.pending.reserve_exact(checks.pending_locations.len());
        }
        let mut pending = checks.pending_locations.into_iter().peekable();
        for (index, f) in checks.findings.into_iter().enumerate() {
            let node = pending.next_if(|(i, _)| *i == index);
            if self.reserve(uri, None) {
                if let Some((_, at)) = node {
                    self.pending.push((self.diagnostics.len(), at.to_owned()));
                }
                self.diagnostics.push(api::Finding {
                    rule: Some(f.rule),
                    status: f.status,
                    code: f.code,
                    message: f.message,
                    uri: uri.map(str::to_owned),
                    keyword: f.keyword,
                    schema: f.schema,
                    details: f.details,
                    location: f.location,
                });
            }
        }
    }
    pub(super) fn shape(&mut self, shape: Shape, at: Origin<'_>) {
        let result = shape.check(at.value, self.remaining.max_findings);
        if matches!(&result, Ok(problems) if !problems.violated) {
            return;
        }
        let key = (at.uri.cloned(), backend::ref_id(at.value), shape as usize);
        if self.reported.contains(&key) {
            return;
        }
        let before = self.diagnostics.len();
        let mut checks = self.checks(at.uri);
        checks.fixed_checked(at.value, Rule::Obi02, result);
        self.merge(at.uri, checks);
        if self.diagnostics.len() > before {
            self.reported.insert(key);
        }
    }
    pub(super) fn input(&mut self, uri: Option<&str>, error: &InputError) {
        let limit = error.kind() == InputErrorKind::Limit;
        let status = if limit {
            RuleStatus::Inconclusive
        } else {
            RuleStatus::Violated
        };
        self.update("OBI-01", status);
        if self.reserve(uri, None) {
            self.diagnostics.push(api::Finding {
                rule: Some("OBI-01"),
                status,
                code: error.code(),
                message: if limit {
                    input_limit_message(error.code(), JsonLimits::default())
                } else {
                    parse_error_message(error.code()).into()
                },
                uri: uri.map(str::to_owned),
                keyword: None,
                schema: None,
                details: None,
                location: Some(backend::input_error_location(error)),
            });
        }
    }
    pub(super) fn stop(&mut self, snapshot: &Snapshot, role: Role, at: Origin<'_>, stop: &Stop) {
        use Violation::*;
        let site = Origin {
            value: at.value.get("$ref").unwrap_or(at.value),
            ..at
        };
        let reference = site.value.as_str();
        let address = || {
            reference
                .as_deref()
                .expect("checked native address")
                .split('#')
                .next()
                .unwrap()
        };
        let (rule, code, message) = match stop {
            Stop::Invalid(Input(error)) => return self.input(Some(address()), error),
            Stop::Invalid(DuplicateMember | UnpairedSurrogate) => {
                let (uri, resource) = snapshot
                    .resources
                    .get_key_value(address())
                    .expect("reached representation");
                let document = resource
                    .parsed()
                    .expect("admitted text")
                    .as_ref()
                    .expect("parsed JSON");
                let (value, code, message) = if matches!(stop, Stop::Invalid(DuplicateMember)) {
                    (
                        backend::duplicate_member_names(document).next().unwrap(),
                        "duplicate-member",
                        "A decoded member name is repeated.",
                    )
                } else {
                    (
                        backend::unpaired_strings(document).next().unwrap(),
                        "unpaired-surrogate",
                        "A JSON string contains an unpaired surrogate.",
                    )
                };
                return self.at(
                    Some("OBI-01"),
                    RuleStatus::Violated,
                    code,
                    message,
                    Origin {
                        uri: Some(uri),
                        document,
                        value,
                    },
                );
            }
            Stop::Invalid(ExpectedObject) => {
                // Selection already proved the violation, even when the caller
                // keeps no diagnostics. Use the role's fixed schema for the
                // exact keyword and operand, retaining the native stop code.
                self.update("OBI-02", RuleStatus::Violated);
                let shape = entry_shape(role);
                let key = (at.uri.cloned(), backend::ref_id(at.value), shape as usize);
                if self.reported.contains(&key) {
                    return;
                }
                let before = self.diagnostics.len();
                if let Some((message, index)) = shape.object_type_error() {
                    if self.reserve(at.address(), Some(at)) {
                        let fact = &fixed_facts()[index];
                        self.pending.push((before, at.value.to_owned()));
                        self.diagnostics.push(api::Finding {
                            rule: Some("OBI-02"),
                            status: RuleStatus::Violated,
                            code: "expected-object",
                            message: message.into(),
                            uri: at.address().map(str::to_owned),
                            keyword: Some(fact.keyword),
                            schema: Some(fact.schema.clone()),
                            details: fact.details.clone(),
                            location: None,
                        });
                        self.reported.insert(key);
                    }
                } else {
                    self.shape(shape, at);
                    for finding in &mut self.diagnostics[before..] {
                        finding.code = "expected-object";
                    }
                }
                return;
            }
            Stop::Invalid(ReferenceShape) => (
                "OBI-15",
                "reference-shape",
                "Expected a string $ref and only optional x- extensions.",
            ),
            Stop::Invalid(Uri) => (
                "OBI-15",
                "reference-uri",
                "Expected a fragment alone or an absolute URI.",
            ),
            Stop::Invalid(Pointer) => (
                "OBI-15",
                "reference-pointer",
                "The fragment must decode to a JSON Pointer.",
            ),
            Stop::Invalid(AbsentResource) => (
                "OBI-16",
                "absent-resource",
                "The resource is confirmed absent.",
            ),
            Stop::Invalid(Missing) => (
                "OBI-16",
                "missing-target",
                "The physical pointer selects no value.",
            ),
            Stop::Invalid(Cycle) => (
                "OBI-16",
                "reference-cycle",
                "A reference repeats on this path.",
            ),
            Stop::Incomplete(gap) => {
                let (code, message) = match gap {
                    Gap::Unavailable => (
                        "unavailable",
                        "No representation is available for this address.",
                    ),
                    Gap::HopLimit => ("hop-limit", "The native lookup allowance was exhausted."),
                    Gap::ByteLimit => (
                        "reference-byte-limit",
                        "The native reference text allowance was exhausted.",
                    ),
                    Gap::WorkLimit => (
                        "work-limit",
                        "The selected value exceeds the remaining traversal allowance.",
                    ),
                    Gap::ResourceLimit => (
                        "resource-limit",
                        "The supplied resource set exceeded its admission allowance.",
                    ),
                    Gap::AdmissionLimit => {
                        let resource = &snapshot.resources[address()];
                        return self.input(
                            Some(address()),
                            resource.parsed().unwrap().as_ref().unwrap_err(),
                        );
                    }
                };
                return self.at(None, RuleStatus::Inconclusive, code, message, site);
            }
        };
        self.at(Some(rule), RuleStatus::Violated, code, message, site);
    }
}
