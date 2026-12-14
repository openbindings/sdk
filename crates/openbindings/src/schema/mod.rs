//! Contextual schemas retained from conformant document snapshots.
pub(crate) mod evaluation;
pub(crate) mod inventory;
pub(crate) mod references;
pub(crate) mod resources;
use crate::*;
pub use evaluation::*;
pub use inventory::{ResourceBase, ResourceIdentity, SchemaEnvironment, SchemaNode};
pub use references::{
    Reference, ReferenceLimits, ReferenceRefusal, ReferenceReport, ReferenceResolution,
};
pub use references::{ReferenceDefect, ReferenceTarget, ResolutionFailure, ResolutionFailureKind};
pub use resources::*;
use std::fmt;

/// A contained schema and the conformant document that gives it meaning.
/// Cloning retains the same immutable snapshot. A schema remains usable after
/// its operation, document handle, or assessment has been dropped.
///
/// ```compile_fail,E0451
/// use openbindings::*;
/// fn forge(document: ConformantDocument, value: JsonValue) {
///     let _ = Schema { document, value };
/// }
/// ```
#[derive(Clone)]
pub struct Schema {
    document: ConformantDocument,
    value: JsonValue,
    // Separate cache authority for each physical §7 environment.
    embedding: Option<Document>,
    native_uri: Option<std::sync::Arc<str>>,
}
#[derive(Clone, Copy)]
pub(crate) enum Side {
    Input,
    Output,
}
impl fmt::Debug for Schema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Schema").finish_non_exhaustive()
    }
}
impl Schema {
    pub(crate) fn contained(document: &ConformantDocument, value: JsonValue) -> Self {
        Self {
            document: document.clone(),
            native_uri: None,
            embedding: document
                .effective
                .as_ref()
                .and_then(|model| model.consumer_environment.clone()),
            value,
        }
    }
    pub(crate) fn declared(operation: &Operation, side: Side) -> Option<Self> {
        let mut schema = Self::contained(operation.document(), operation.field(side)?.to_owned());
        if let Some(model) = &operation.document().effective {
            schema.embedding = Some(model.embedding(operation.key()).clone());
            schema.native_uri = model.operation_uri(operation.key());
        }
        Some(schema)
    }
    /// Retain the original exact schema value. Absence is represented by the
    /// document slot's `None`, never by a fabricated true schema.
    pub fn json(&self) -> JsonValue {
        self.value.clone()
    }
    /// Borrow the document snapshot that establishes this schema's context.
    pub fn document(&self) -> &ConformantDocument {
        &self.document
    }
    /// Exact native address of the physical document containing this schema,
    /// or None for the consumer. This is independent of JSON Schema retrieval
    /// identity, nested identifiers and the evaluation base.
    pub fn native_uri(&self) -> Option<&str> {
        self.native_uri.as_deref()
    }
    /// Locate this schema in its physical embedding, without a generated URI.
    /// Use [`Self::native_uri`] alongside this pointer to distinguish carriers.
    pub fn location(&self) -> SchemaOrigin {
        SchemaOrigin::new(
            None,
            openbindings_internal_json::backend::exact_pointer(self.value.view()),
        )
    }
    /// Prepare with a concrete evaluator, explicit immutable external inputs,
    /// default preparation limits and no cancellation.
    /// A ready validator may still return any of the four value outcomes.
    ///
    /// # Errors
    /// Preparation failure judges no value and does not establish undefinedness.
    pub fn prepare<E: SchemaEvaluator + ?Sized>(
        &self,
        evaluator: &E,
        external: &ExternalSchemas,
    ) -> Result<PreparedSchema<E::Validator>, PreparationFailure> {
        self.prepare_with_control(
            evaluator,
            external,
            &PreparationLimits::default(),
            &crate::control::NeverCancelled,
        )
    }
    /// Prepare with explicit limits and cooperative cancellation. A validator is
    /// not returned after cancellation, including cancellation observed as the evaluator finishes.
    /// Failed attempts do not poison immutable inputs or later retries.
    /// Pass [`NeverCancelled`] for explicit limits without cancellation.
    ///
    /// # Errors
    /// Returns preparation failure, separately from every per-value outcome.
    pub fn prepare_with_control<E: SchemaEvaluator + ?Sized>(
        &self,
        evaluator: &E,
        external: &ExternalSchemas,
        limits: &PreparationLimits,
        control: &dyn WorkControl,
    ) -> Result<PreparedSchema<E::Validator>, PreparationFailure> {
        control.check()?;
        let result = evaluator.prepare(
            EvaluationRequest {
                root: SchemaRoot::Contained(self),
                external_schemas: external,
            },
            limits,
            control,
        );
        control.check()?;
        result.map(|validator| PreparedSchema { validator })
    }
}
