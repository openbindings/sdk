//! The one error for an interface carrier with the wrong shape.
use openbindings::Pointer;
use std::fmt;

/// Why an interface carrier has the wrong shape: a context object or challenge,
/// a kind-description or source-pull record, or a request.
///
/// Labels on field variants are available for inspection but omitted from
/// `Display` and `Debug`; formatting never includes caller or provider data.
/// Later versions may add kinds, so a `match` needs a fallback arm.
#[derive(Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CarrierErrorKind {
    /// A routing name or code contains an unpaired UTF-16 unit.
    UnpairedString,
    /// A required nonempty array is empty.
    EmptyArray,
    /// The operation and binding fields do not form one address.
    InvalidAddress,
    /// An object carrier was required.
    ExpectedObject,
    /// A carrier repeats a decoded member name, or an object anywhere in a context
    /// repeats one.
    DuplicateMember,
    /// A closed carrier contains a member it does not define.
    UnexpectedMember,
    /// A required published field is absent. A name several carriers share is
    /// labelled with its carrier, as `check/description` or `existing/message`.
    MissingField(&'static str),
    /// A published field has the wrong JSON type or an invalid finite value,
    /// labelled the same way.
    FieldType(&'static str),
    /// A required nonempty string is empty, labelled the same way.
    EmptyString(&'static str),
    /// Encoding a typed carrier exceeds the default exact-JSON admission limits.
    InputLimit,
    /// A kind's operation-key support list repeats a key.
    DuplicateSupport,
    /// A kind's check disclosure contradicts its support claims.
    InconsistentCheckSupport,
    /// A kind's pull disclosure contradicts its support claims.
    InconsistentPullSupport,
    /// A kind's invocation disclosure contradicts its support claims.
    InconsistentInvokeSupport,
    /// A pull report's existing entry names zero or several entry types.
    ExistingTarget,
    /// A pull report row's status contradicts its accompanying fields.
    StatusFields,
    /// A pull proposal carries a known field the kind does not own.
    ProposalAuthority,
    /// A binding proposal carries none of data, input, output or remove.
    EmptyBindingProposal,
    /// A pull report's uses list repeats an exact label.
    DuplicateUse,
}
impl fmt::Debug for CarrierErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnpairedString => "UnpairedString",
            Self::EmptyArray => "EmptyArray",
            Self::InvalidAddress => "InvalidAddress",
            Self::ExpectedObject => "ExpectedObject",
            Self::DuplicateMember => "DuplicateMember",
            Self::UnexpectedMember => "UnexpectedMember",
            Self::MissingField(_) => "MissingField { .. }",
            Self::FieldType(_) => "FieldType { .. }",
            Self::EmptyString(_) => "EmptyString { .. }",
            Self::InputLimit => "InputLimit",
            Self::DuplicateSupport => "DuplicateSupport",
            Self::InconsistentCheckSupport => "InconsistentCheckSupport",
            Self::InconsistentPullSupport => "InconsistentPullSupport",
            Self::InconsistentInvokeSupport => "InconsistentInvokeSupport",
            Self::ExistingTarget => "ExistingTarget",
            Self::StatusFields => "StatusFields",
            Self::ProposalAuthority => "ProposalAuthority",
            Self::EmptyBindingProposal => "EmptyBindingProposal",
            Self::DuplicateUse => "DuplicateUse",
        })
    }
}
impl fmt::Display for CarrierErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnpairedString => "a routing name or code contains an unpaired surrogate",
            Self::EmptyArray => "a carrier array must not be empty",
            Self::InvalidAddress => {
                "the carrier does not give one valid operation or binding address"
            }
            Self::ExpectedObject => "expected an object carrier",
            Self::DuplicateMember => "a carrier member is repeated",
            Self::UnexpectedMember => "the carrier contains an unexpected member",
            Self::MissingField(_) => "a required carrier field is absent",
            Self::FieldType(_) => "a carrier field has an invalid value",
            Self::EmptyString(_) => "a carrier field must not be empty",
            Self::InputLimit => "the carrier exceeds exact JSON admission limits",
            Self::DuplicateSupport => "the support list repeats an operation key",
            Self::InconsistentCheckSupport => "check disclosure contradicts support claims",
            Self::InconsistentPullSupport => "pull disclosure contradicts support claims",
            Self::InconsistentInvokeSupport => "invoke disclosure contradicts support claims",
            Self::ExistingTarget => "an existing entry must name exactly one entry type",
            Self::StatusFields => "the report status contradicts its accompanying fields",
            Self::ProposalAuthority => "the proposal exceeds the kind's edit authority",
            Self::EmptyBindingProposal => {
                "a binding proposal requires data, input, output or remove"
            }
            Self::DuplicateUse => "the uses list repeats a label",
        })
    }
}

/// An interface carrier with the wrong shape, located when the decoder knows where.
///
/// Every carrier the companions admit, from a context object to a pull report,
/// refuses a wrong shape with this one type. A location contains only fixed
/// carrier field names and numeric indices, never an authored member name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CarrierError {
    kind: CarrierErrorKind,
    pointer: Option<Pointer>,
}
impl CarrierError {
    /// A failure of `kind`, located by `pointer` relative to the admitted carrier.
    pub fn new(kind: CarrierErrorKind, pointer: Option<Pointer>) -> Self {
        Self { kind, pointer }
    }
    /// Read the Copy category independently of the optional location.
    pub fn kind(&self) -> CarrierErrorKind {
        self.kind
    }
    /// Borrow the failing location relative to the admitted carrier, such as
    /// `/supports/1`, `/report/existing/1` or `/context`. An ambiguous member
    /// name locates its containing object; a failure inside an opaque context
    /// locates the context without repeating any member name.
    pub fn pointer(&self) -> Option<&Pointer> {
        self.pointer.as_ref()
    }
}
impl From<CarrierErrorKind> for CarrierError {
    fn from(kind: CarrierErrorKind) -> Self {
        Self::new(kind, None)
    }
}
impl fmt::Display for CarrierError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.kind.fmt(f)
    }
}
impl std::error::Error for CarrierError {}
