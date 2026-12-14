//! Rule evidence is independent of both diagnostic budgets. Reserve the
//! physical URI and pointer before copying either into an explanation.
use super::*;
use native::Gap;

pub(super) struct Findings {
    pub(super) evidence: BTreeMap<&'static str, Evidence>,
    pub(super) contradiction: bool,
    pub(super) incomplete: bool,
    remaining: ValidationLimits,
    pub(super) diagnostics: Vec<api::Finding>,
    pub(super) truncated: bool,
}

impl Findings {
    pub(super) fn new(limits: api::Limits) -> Self {
        Self {
            evidence: DOCUMENT_RULES
                .into_iter()
                .chain(["OBI-15", "OBI-16"])
                .map(|id| (id, Evidence::Met))
                .collect(),
            contradiction: false,
            incomplete: false,
            remaining: ValidationLimits {
                max_findings: limits.max_findings,
                max_pointer_bytes: limits.max_pointer_bytes,
            },
            diagnostics: vec![],
            truncated: false,
        }
    }
    pub(super) fn update(&mut self, rule: &'static str, status: Evidence) {
        self.incomplete |= status == Evidence::Inconclusive;
        let current = self.evidence.get_mut(rule).expect("draft rule");
        if status == Evidence::Violated || (*current == Evidence::Met && status != Evidence::Met) {
            *current = status;
        }
    }
    fn reserve(&mut self, uri: Option<&str>, value: Option<JsonRef<'_>>) -> bool {
        let allowance = &mut self.remaining;
        if allowance.max_findings > 0
            && let Some(left) = allowance
                .max_pointer_bytes
                .checked_sub(uri.map_or(0, str::len))
            && let Some(size) = value.map_or(Some(0), |v| backend::location_pointer_size(v, left))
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
        status: Evidence,
        code: &'static str,
        message: &'static str,
        site: Origin<'_>,
    ) {
        if let Some(rule) = rule {
            self.update(rule, status);
        }
        if self.reserve(site.address(), Some(site.value)) {
            self.diagnostics.push(api::Finding {
                rule,
                status,
                code,
                message: message.into(),
                uri: site.address().map(str::to_owned),
                location: Some(site.value.location()),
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
        self.at(Some(rule), Evidence::Violated, code, message, site);
    }
    pub(super) fn impossible(
        &mut self,
        code: &'static str,
        message: &'static str,
        site: Origin<'_>,
    ) {
        self.contradiction = true;
        self.at(None, Evidence::Violated, code, message, site);
    }
    pub(super) fn checks<'a>(&self) -> Checks<'a> {
        Checks::with_limits(self.remaining)
    }
    pub(super) fn merge(&mut self, uri: Option<&Arc<str>>, mut checks: Checks<'_>) {
        // Checks accounts for pointers within its own arena. The remaining
        // allowance also has to cover each retained physical address.
        self.remaining.max_pointer_bytes = checks.pointer_bytes;
        checks.locate_findings();
        for (rule, status) in DOCUMENT_RULES.into_iter().zip(checks.evidence) {
            self.update(rule, status);
        }
        self.truncated |= checks.truncated;
        let uri = uri.map(AsRef::as_ref);
        for f in checks.findings {
            if self.reserve(uri, None) {
                self.diagnostics.push(api::Finding {
                    rule: Some(f.rule),
                    status: f.status,
                    code: f.code,
                    message: f.message,
                    uri: uri.map(str::to_owned),
                    location: f.location,
                });
            }
        }
    }
    pub(super) fn shape(&mut self, shape: Shape, at: Origin<'_>) {
        let why = match shape {
            Shape::Consumer => "The consumer does not match the draft document schema.",
            Shape::Reference => {
                "Expected a closed native reference with an absolute URI or fragment."
            }
            Shape::Operation => "The selected object does not match the operation definition.",
            Shape::Binding => "The selected object does not match the binding definition.",
            Shape::Source => "The selected object does not match the source definition.",
            Shape::Dependency => "The selected object does not match the dependency definition.",
            Shape::Example => "The selected object does not match the example definition.",
        };
        match shape.accepts(at.value) {
            Ok(true) => (),
            Ok(false) => self.at(
                Some("OBI-02"),
                Evidence::Violated,
                "schema-mismatch",
                why,
                at,
            ),
            Err(_) => self.at(
                Some("OBI-02"),
                Evidence::Inconclusive,
                "schema-check-inconclusive",
                "The draft schema check could not complete.",
                at,
            ),
        }
    }
    pub(super) fn input(&mut self, uri: Option<&str>, error: &InputError) {
        let limit = error.kind() == InputErrorKind::Limit;
        let status = if limit {
            Evidence::Inconclusive
        } else {
            Evidence::Violated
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
                location: Some(backend::input_error_location(error)),
            });
        }
    }
    pub(super) fn stop(&mut self, snapshot: &Snapshot, at: Origin<'_>, stop: &Stop) {
        use Violation::*;
        let site = Origin {
            value: at.value.get("$ref").unwrap_or(at.value),
            ..at
        };
        let address = || {
            site.value
                .as_str()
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
                    Evidence::Violated,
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
                ("OBI-02", "expected-object", "Expected a terminal object.")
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
                return self.at(None, Evidence::Inconclusive, code, message, site);
            }
        };
        self.at(Some(rule), Evidence::Violated, code, message, site);
    }
}
