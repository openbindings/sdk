//! A directional finding as data, beside its reason for people.
use crate::{ComparisonFailure as Failure, ComparisonSide, Direction, budget::Attempt};
use openbindings::{JsonLimits, JsonValue, Pointer};
use std::fmt;

/// What decided a directional answer other than compatible, as data.
///
/// A [`crate::Comparison`]'s reason names the profile finding that carries its
/// verdict: the deciding keyword, the path to it when it is nested, and the values
/// it compared. A decision holds the same facts, so a caller can render or match a
/// finding without reading the reason's words, which may change. The reason stays
/// the text for people.
///
/// ```
/// use openbindings::JsonValue;
/// use openbindings_schema_comparison::{ComparisonLimits, Direction, ComparisonContext, SchemaInput, Verdict, compare};
/// let schema = |text: &str| {
///     let value = JsonValue::parse(text).unwrap();
///     ComparisonContext::new(value.clone()).schema(value)
/// };
/// let target = schema(r#"{"properties":{"count":{"type":"number"}}}"#);
/// let candidate = schema(r#"{"properties":{"count":{"type":"integer"}}}"#);
/// let answer = compare(Direction::Input, &target, &candidate, &ComparisonLimits::default()).unwrap();
/// assert_eq!(answer.verdict(), Verdict::Incompatible);
/// let decision = answer.decision().unwrap();
/// assert_eq!(decision.path().as_str(), Some("/properties/count"));
/// assert_eq!(decision.keyword(), "type");
/// let allowed = decision.target().unwrap();
/// assert_eq!((allowed.keyword(), allowed.value().view().as_str().as_deref()), ("type", Some("number")));
/// assert!(decision.candidate().is_none());
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct Decision {
    // Escaped RFC 6901 units, so a member name keeps an unpaired surrogate.
    path: Vec<u16>,
    keyword: &'static str,
    target: Option<Operand>,
    candidate: Option<Operand>,
    pub(crate) unresolved: Option<Unresolved>,
}
impl fmt::Debug for Decision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decision")
            .field("keyword", &self.keyword)
            .field("unresolved", &self.unresolved)
            .finish_non_exhaustive()
    }
}
impl Decision {
    /// Where the finding was made: a JSON Pointer from the compared schema through
    /// `properties/<name>`, `items` and `additionalProperties` steps, empty at the
    /// compared schema itself. Steps follow the normalized schema, so one can pass
    /// through a schema a reference reached or an `allOf` merged.
    pub fn path(&self) -> Pointer {
        Pointer::from_utf16(&self.path).expect("escaped pointer units")
    }
    /// The deciding keyword the reason starts with: `type`, `required`, `const`,
    /// `enum`, `anyOf`, `additionalProperties` or a bound such as `minimum` or
    /// `maxLength`; `properties` for a declared property the receiving side does not
    /// allow; `top` when an unconstrained flowing schema meets a constrained receiver;
    /// `outside-profile` where the profile has no rule for the difference; and
    /// `reference-cycle` where a reference closes a cycle at a non-identical position.
    pub fn keyword(&self) -> &'static str {
        self.keyword
    }
    /// The target's value the reason names, when it names one.
    pub fn target(&self) -> Option<&Operand> {
        self.target.as_ref()
    }
    /// The candidate's value the reason names, when it names one.
    pub fn candidate(&self) -> Option<&Operand> {
        self.candidate.as_ref()
    }
    /// Why a failure the finding states leaves the answer indeterminate rather than
    /// incompatible. `None` when the finding decided the verdict as stated.
    pub fn unresolved(&self) -> Option<Unresolved> {
        self.unresolved
    }

    /// Storage the decision keeps once its comparison is returned.
    pub(crate) fn retained_bytes(&self) -> usize {
        let operands = [&self.target, &self.candidate]
            .into_iter()
            .flatten()
            .map(|operand| operand.value.encoded_len().saturating_mul(2))
            .fold(0, usize::saturating_add);
        size_of::<Self>()
            .saturating_add(self.path.len().saturating_mul(2))
            .saturating_add(operands)
    }
    pub(crate) fn new(keyword: &'static str) -> Self {
        Self {
            path: Vec::new(),
            keyword,
            target: None,
            candidate: None,
            unresolved: None,
        }
    }
    /// The flowing side's value: the target's on input, the candidate's on output.
    pub(crate) fn flowing(
        self,
        direction: Direction,
        keyword: &'static str,
        json: &str,
        attempt: &mut Attempt<'_>,
    ) -> Result<Self, Failure> {
        let side = match direction {
            Direction::Input => ComparisonSide::Target,
            Direction::Output => ComparisonSide::Candidate,
        };
        self.side(side, keyword, json, attempt)
    }
    /// The receiving side's value: the candidate's on input, the target's on output.
    pub(crate) fn receiving(
        self,
        direction: Direction,
        keyword: &'static str,
        json: &str,
        attempt: &mut Attempt<'_>,
    ) -> Result<Self, Failure> {
        let side = match direction {
            Direction::Input => ComparisonSide::Candidate,
            Direction::Output => ComparisonSide::Target,
        };
        self.side(side, keyword, json, attempt)
    }
    /// One side's value, read back from the exact JSON text its reason renders.
    pub(crate) fn side(
        mut self,
        side: ComparisonSide,
        keyword: &'static str,
        json: &str,
        attempt: &mut Attempt<'_>,
    ) -> Result<Self, Failure> {
        attempt.work(json.len().saturating_add(1))?;
        attempt.allocate(json.len().saturating_mul(2).saturating_add(64))?;
        // The text was rendered from an admitted value within the comparison's depth
        // ceiling, which is far below the reader's default; every node takes a byte.
        let mut limits = JsonLimits::default();
        limits.max_bytes = json.len();
        limits.max_nodes = json.len();
        let operand = JsonValue::parse_with_limits(json, limits)
            .ok()
            .map(|value| Operand { keyword, value });
        debug_assert!(operand.is_some(), "rendered operands are JSON");
        match side {
            ComparisonSide::Candidate => self.candidate = operand,
            _ => self.target = operand,
        }
        Ok(self)
    }
    /// Prefix one step as the walk unwinds toward the compared schema.
    pub(crate) fn enter(
        &mut self,
        step: &crate::directional::Step<'_>,
        attempt: &mut Attempt<'_>,
    ) -> Result<(), Failure> {
        use crate::directional::Step;
        let mut units: Vec<u16> = Vec::new();
        match step {
            Step::Property(name) => {
                units.extend("/properties/".encode_utf16());
                for &unit in *name {
                    match unit {
                        0x7e => units.extend("~0".encode_utf16()),
                        0x2f => units.extend("~1".encode_utf16()),
                        _ => units.push(unit),
                    }
                }
            }
            Step::Items => units.extend("/items".encode_utf16()),
            Step::AdditionalProperties => units.extend("/additionalProperties".encode_utf16()),
        }
        let length = units.len().saturating_add(self.path.len());
        attempt.work(length)?;
        attempt.allocate(length.saturating_mul(2))?;
        units.extend_from_slice(&self.path);
        self.path = units;
        Ok(())
    }
}

/// One side's value in a [`Decision`].
#[derive(Clone)]
pub struct Operand {
    keyword: &'static str,
    value: JsonValue,
}
impl fmt::Debug for Operand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Operand")
            .field("keyword", &self.keyword)
            .finish_non_exhaustive()
    }
}
impl PartialEq for Operand {
    fn eq(&self, other: &Self) -> bool {
        self.keyword == other.keyword && self.value.text() == other.value.text()
    }
}
impl Eq for Operand {}
impl Operand {
    /// The keyword the value comes from in that side's schema. It differs from the
    /// decision's keyword for an exclusive bound (`exclusiveMinimum` under
    /// `minimum`) and for a flowing value an `enum` supplies under `const`.
    pub fn keyword(&self) -> &'static str {
        self.keyword
    }
    /// The exact value: a type or property name as a string, a `const` or `enum`
    /// value, a bound, or, for `anyOf`, the variant's zero-based index.
    pub fn value(&self) -> &JsonValue {
        &self.value
    }
}

/// Why a failure leaves a directional answer indeterminate: the profile cannot
/// show that a value which flows actually fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unresolved {
    /// The flowing side's `const` or `enum` may exclude every failing value.
    FiniteFlow,
    /// The flowing side's `anyOf` needs evidence from its alternatives.
    UnionFlow,
    /// An integer flowing side's endpoint does not establish a failing integer.
    IntegerEndpoint,
    /// The flowing side's interval admits at most one number.
    SingletonInterval,
    /// Other flowing constraints, or a flowing type limited to null or boolean, may
    /// exclude every value the receiving schema's `const` or `enum` refuses.
    NoEligibleValue,
    /// The authored value that fails may not be one that flows.
    AuthoredValue,
    /// Comparing alternatives pairwise shows neither inclusion nor a common failure.
    PairwiseCoverage,
}
impl Unresolved {
    /// The words the reason gives after `unresolved:`.
    pub(crate) fn words(self) -> &'static str {
        match self {
            Self::FiniteFlow => "flowing const or enum may exclude the failure",
            Self::UnionFlow => "flowing anyOf requires union evidence",
            Self::IntegerEndpoint => "integer endpoint does not establish a failure",
            Self::SingletonInterval => "flowing interval admits at most one number",
            Self::NoEligibleValue => "finite restriction has no eligible flowing value",
            Self::AuthoredValue => "authored value does not establish a flowing failure",
            Self::PairwiseCoverage => {
                "pairwise coverage does not establish inclusion or a common failure"
            }
        }
    }
}
