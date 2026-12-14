use crate::CarrierError;
use openbindings::{DocumentValidation, EditError, Pointer, VersionRefusal};
use std::fmt;

/// Request shape or original document admission failure, before provider work.
///
/// New failure categories may be added. Handle unknown categories by refusing
/// the attempt or propagating the original error. Exhaustive downstream matches
/// are intentionally rejected:
///
/// ```compile_fail,E0004
/// use openbindings_source_pull::RequestError;
/// fn classify(error: RequestError) {
///     match error {
///         RequestError::Shape(_) => (),
///         RequestError::Interface(_) => (),
///         RequestError::Version(_) => (),
///     }
/// }
/// ```
#[non_exhaustive]
pub enum RequestError {
    /// The request carrier has the wrong shape, located when known. Formatting
    /// omits field labels; read them from [`CarrierError::kind`].
    Shape(CarrierError),
    /// The original document did not conform to OpenBindings.
    Interface(DocumentValidation),
    /// The original document requests an unsupported specification version.
    Version(VersionRefusal),
}
impl fmt::Debug for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shape(_) => f.write_str("Shape { .. }"),
            Self::Interface(_) => f.write_str("Interface { .. }"),
            Self::Version(_) => f.write_str("Version { .. }"),
        }
    }
}
impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Shape(_) => "source-pull request has an invalid shape",
            Self::Interface(_) => "source-pull request requires a conformant document",
            Self::Version(_) => "source-pull request version is not supported",
        })
    }
}
impl std::error::Error for RequestError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Shape(error) => Some(error),
            Self::Version(error) => Some(error),
            Self::Interface(_) => None,
        }
    }
}

/// A result contradicts a mechanically checkable relationship in the publication.
/// This does not judge kind-owned fidelity, change classification or completeness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RelationshipErrorKind {
    /// An identifier cannot name a conformant document entry.
    Identifier,
    /// An addition replaces an original key or an operation key collides with an alias.
    KeyCollision,
    /// An added binding does not name the pulled source.
    BindingSource,
    /// Added reports do not cover added bindings exactly once.
    AddedCoverage,
    /// A report's operation differs from the operation key its binding names.
    BindingOperation,
    /// Reused does not identify an original operation, or ordinary does not identify a new one.
    Reuse,
    /// Existing reports do not cover the original source's bindings exactly once.
    ExistingCoverage,
    /// An existing target is absent or belongs to a different source.
    ExistingTarget,
    /// A binding report's references label is malformed or names no input schema or operation slot.
    ReferenceTarget,
    /// An omitted existing, alsoIdentifies or through label is malformed or names no input entry.
    OmittedTarget,
    /// An existing report repeats the same entry type and key.
    DuplicateTarget,
    /// A uses label is malformed, repeated, names no addition, or names its own binding.
    Uses,
}
/// A contradicted relationship, located at its offending provider-report row when present.
/// If two report rows conflict, the later row in that collection is located.
/// Missing coverage and additions with no corresponding report row have no row pointer.
/// Pointers contain only fixed collection labels and numeric indices, never document values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelationshipError {
    kind: RelationshipErrorKind,
    pointer: Option<Pointer>,
}
impl RelationshipError {
    /// Read the Copy relationship category independently of its location.
    pub fn kind(&self) -> RelationshipErrorKind {
        self.kind
    }
    /// Borrow the exact offending row, such as `/report/added/2`, when one exists.
    /// A collision between report rows identifies the later row in report order.
    pub fn pointer(&self) -> Option<&Pointer> {
        self.pointer.as_ref()
    }
}
impl From<RelationshipErrorKind> for RelationshipError {
    fn from(kind: RelationshipErrorKind) -> Self {
        Self {
            kind,
            pointer: None,
        }
    }
}
impl fmt::Display for RelationshipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("source-pull result contradicts a document relationship")
    }
}
impl std::error::Error for RelationshipError {}
/// Failure of local result validation, distinct from a provider's operational error.
///
/// New failure categories may be added. Handle unknown categories by refusing
/// the attempt or propagating the original error. Exhaustive downstream matches
/// are intentionally rejected:
///
/// ```compile_fail,E0004
/// use openbindings_source_pull::PullValidationError;
/// fn classify(error: PullValidationError) {
///     match error {
///         PullValidationError::MissingSource => (),
///         PullValidationError::Relationship(_) => (),
///         PullValidationError::LimitExceeded(_) => (),
///         PullValidationError::Cancelled => (),
///         PullValidationError::Edit(_) => (),
///         PullValidationError::Prospective(_) => (),
///         PullValidationError::Version(_) => (),
///     }
/// }
/// ```
#[non_exhaustive]
pub enum PullValidationError {
    /// The source to pull is absent from the original document.
    MissingSource,
    /// The current report and edit model cannot preserve native reference ownership.
    UnsupportedNativeReferences,
    /// Draft additions failed assessment under the request's authority.
    InvalidDraftAdditions,
    /// A report/document relationship was contradicted. The cause is available through `Error::source()`.
    Relationship(RelationshipError),
    /// A finite local handoff or relationship allowance was exhausted. Formatting omits the label; match to read it.
    LimitExceeded(&'static str),
    /// The caller cancelled local work.
    Cancelled,
    /// The SDK could not build the pulled document under the original JSON limits.
    Edit(EditError),
    /// Adding all declared additions did not conform to OpenBindings.
    Prospective(DocumentValidation),
    /// The SDK refused the pulled document's specification version.
    Version(VersionRefusal),
}
impl PullValidationError {
    pub(crate) fn at_row(mut self, collection: &'static str, index: usize) -> Self {
        if let Self::Relationship(error) = &mut self {
            error.pointer = Some(
                format!("/report/{collection}/{index}")
                    .parse()
                    .expect("fixed report row pointer"),
            );
        }
        self
    }
}
impl From<RelationshipErrorKind> for PullValidationError {
    fn from(kind: RelationshipErrorKind) -> Self {
        Self::Relationship(kind.into())
    }
}
impl From<RelationshipError> for PullValidationError {
    fn from(value: RelationshipError) -> Self {
        Self::Relationship(value)
    }
}
impl fmt::Debug for PullValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDraftAdditions => f.write_str("InvalidDraftAdditions"),
            Self::MissingSource => f.write_str("MissingSource"),
            Self::UnsupportedNativeReferences => f.write_str("UnsupportedNativeReferences"),
            Self::Relationship(e) => f.debug_tuple("Relationship").field(e).finish(),
            Self::LimitExceeded(_) => f.write_str("LimitExceeded { .. }"),
            Self::Cancelled => f.write_str("Cancelled"),
            Self::Edit(_) => f.write_str("Edit { .. }"),
            Self::Prospective(_) => f.write_str("Prospective { .. }"),
            Self::Version(_) => f.write_str("Version { .. }"),
        }
    }
}
impl fmt::Display for PullValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidDraftAdditions => {
                "source-pull additions require a conformant by-value draft"
            }
            Self::UnsupportedNativeReferences => "source pull does not support native references",
            Self::MissingSource => "source-pull validation requires the selected source",
            Self::Relationship(_) => "source-pull result contradicts a document relationship",
            Self::LimitExceeded(_) => "source-pull validation exceeded a local limit",
            Self::Cancelled => "source-pull validation was cancelled",
            Self::Edit(_) => "source-pull validation could not build the prospective document",
            Self::Prospective(_) => {
                "source-pull additions require a conformant prospective document"
            }
            Self::Version(_) => "source-pull prospective document version is not supported",
        })
    }
}
impl std::error::Error for PullValidationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Relationship(error) => Some(error),
            Self::Edit(error) => Some(error),
            Self::Version(error) => Some(error),
            Self::MissingSource
            | Self::InvalidDraftAdditions
            | Self::UnsupportedNativeReferences
            | Self::LimitExceeded(_)
            | Self::Cancelled
            | Self::Prospective(_) => None,
        }
    }
}
