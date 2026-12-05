//! Explicit owned validator reuse without retaining an evaluator in the driver.
use super::*;
use crate::Context;

/// The part of an operation address still available after preparation fixes the operation.
#[derive(Clone)]
pub enum BindingChoice {
    /// Require exactly one invocable candidate.
    Sole,
    /// Use the first invocable listed key, checking the whole list first.
    Selection(Vec<String>),
    /// Use this binding of the prepared operation without binding selection.
    Binding(String),
}
impl BindingChoice {
    fn address(&self, operation: &str) -> OperationAddress {
        match self {
            Self::Sole => OperationAddress::Operation {
                name: operation.to_owned(),
                selection: None,
            },
            Self::Selection(keys) => OperationAddress::Operation {
                name: operation.to_owned(),
                selection: Some(keys.clone()),
            },
            Self::Binding(key) => OperationAddress::Binding(key.clone()),
        }
    }
}
impl fmt::Debug for BindingChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Sole => "Sole",
            Self::Selection(_) => "Selection { .. }",
            Self::Binding(_) => "Binding { .. }",
        })
    }
}
/// Preparation refused before an invocation exists; no per-value verdict is implied.
///
/// New categories may be added. Handle unknown categories by refusal or
/// propagation. Exhaustive downstream matches are intentionally rejected:
///
/// ```compile_fail,E0004
/// use openbindings_invocation::OperationPreparationFailure;
/// fn classify(value: OperationPreparationFailure) {
///     match value {
///         OperationPreparationFailure::Identification(_) => (),
///         OperationPreparationFailure::Schema(_) => (),
///         OperationPreparationFailure::Cancelled => (),
///     }
/// }
/// ```
#[non_exhaustive]
#[derive(Debug)]
pub enum OperationPreparationFailure {
    /// The name identifies no operation.
    Identification(InvocationError),
    /// A declared direction could not be prepared, with original typed evidence.
    Schema(ValidationFailure),
    /// Cancellation outside a direction's schema preparation, including no schemas.
    Cancelled,
}
impl fmt::Display for OperationPreparationFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Identification(_) => "operation preparation failed to identify the operation",
            Self::Schema(_) => "operation schema preparation failed",
            Self::Cancelled => "operation preparation cancelled",
        })
    }
}
impl std::error::Error for OperationPreparationFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Identification(error) => Some(error),
            Self::Schema(error) => match error.evidence() {
                ValidationEvidence::Preparation(error) => Some(error),
                ValidationEvidence::Evaluation(_) => None,
            },
            Self::Cancelled => None,
        }
    }
}

/// One operation's original snapshot and owned prepared validators. Consuming
/// this owner into an attempt requires no Sync on V. Clone is available only when
/// V is Clone; callers choose whether cloning copies or shares validator state.
pub struct PreparedOperation<V: SchemaValidator> {
    interface: ConformantDocument,
    operation: String,
    schemas: [Option<PreparedSchema<V>>; 2],
    limits: InvocationLimits,
    detail: Detail,
}
impl<V: SchemaValidator> fmt::Debug for PreparedOperation<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedOperation").finish_non_exhaustive()
    }
}
impl<V: SchemaValidator + Clone> Clone for PreparedOperation<V> {
    fn clone(&self) -> Self {
        Self {
            interface: self.interface.clone(),
            operation: self.operation.clone(),
            schemas: self.schemas.clone(),
            limits: self.limits,
            detail: self.detail,
        }
    }
}
impl<P: BindingInvoker, E: SchemaEvaluator> DefaultOperationInvoker<P, E> {
    /// Identify an operation by its key or alias and prepare its declared directions.
    /// The returned owner retains no provider, evaluator or borrowed configuration.
    /// No binding is selected and no provider work starts.
    /// # Errors
    /// Distinguishes operation identification, schema preparation and cancellation
    /// outside a schema. Any name, the empty string included, is looked up. A failed attempt does not poison later ones.
    pub fn prepare(
        &self,
        interface: ConformantDocument,
        name: &str,
        control: &CancellationToken,
    ) -> Result<PreparedOperation<E::Validator>, OperationPreparationFailure> {
        if control.is_cancelled() {
            return Err(OperationPreparationFailure::Cancelled);
        }
        let operation = interface.operation_identified_by(name).ok_or_else(|| {
            OperationPreparationFailure::Identification(error("ERR_OPERATION_NOT_FOUND"))
        })?;
        let schemas = [operation.input(), operation.output()];
        let mut prepared = [None, None];
        for (index, direction) in [Direction::Input, Direction::Output]
            .into_iter()
            .enumerate()
        {
            if let Some(schema) = &schemas[index] {
                prepared[index] = Some(
                    schema
                        .prepare_with_control(
                            &self.evaluator,
                            &self.external,
                            &self.preparation,
                            control,
                        )
                        .map_err(|failure| {
                            OperationPreparationFailure::Schema(ValidationFailure {
                                direction,
                                evidence: ValidationEvidence::Preparation(failure),
                            })
                        })?,
                );
            }
        }
        if control.is_cancelled() {
            return Err(OperationPreparationFailure::Cancelled);
        }
        Ok(PreparedOperation {
            interface,
            operation: operation.key().to_owned(),
            schemas: prepared,
            limits: self.limits,
            detail: self.detail,
        })
    }
}
impl<V: SchemaValidator> PreparedOperation<V> {
    /// Estimate heap bytes this operation keeps alive now, including its
    /// document snapshot, operation name and each present prepared schema.
    ///
    /// Returns `None` if any present schema's validator supplies no estimate;
    /// an absent direction adds nothing. Shared storage is counted per owner,
    /// including storage shared between schema slots and the document. Clones
    /// sharing validator storage therefore report the same estimate. This is
    /// neither resident memory nor what dropping one handle frees. Allocator
    /// overhead and Wasm memory growth are excluded. Accounting runs only
    /// when asked, using existing capacities; later caches can grow the result.
    pub fn retained_bytes(&self) -> Option<usize> {
        let schemas = self
            .schemas
            .iter()
            .flatten()
            .try_fold(0usize, |bytes, schema| {
                schema.retained_bytes().map(|retained| bytes + retained)
            })?;
        Some(self.interface.document().retained_bytes() + self.operation.capacity() + schemas)
    }

    /// Original document supplying binding meaning and schema reference context.
    pub fn interface(&self) -> &ConformantDocument {
        &self.interface
    }
    /// Key of the operation identified during preparation.
    pub fn operation(&self) -> &str {
        &self.operation
    }
    /// Borrow the prepared input schema, absent when no input schema was declared.
    pub fn input(&self) -> Option<&PreparedSchema<V>> {
        self.schemas[0].as_ref()
    }
    /// Borrow the prepared output schema, absent when no output schema was declared.
    pub fn output(&self) -> Option<&PreparedSchema<V>> {
        self.schemas[1].as_ref()
    }
    /// Select a binding of this prepared operation using only the retained
    /// document, the choice and [`CanActOnKind::can_act_on`] queries.
    /// No context is read and no provider invocation or schema work starts.
    /// Read the binding's source, load that source's context, then invoke with
    /// [`BindingChoice::Binding`] and the selected key. To preflight, pass that
    /// key and context in an explicit binding request to the operation invoker.
    /// # Errors
    /// Returns `ERR_BINDING_NOT_FOUND` for a missing binding, a binding of another
    /// operation or no supported candidate; returns `ERR_BINDING_SELECTION_REQUIRED`
    /// for multiple candidates without a choice. The whole ordered list must
    /// belong to this operation before any support query.
    /// This method does not admit the address: an empty ordered list or an empty
    /// key in that list returns `ERR_BINDING_NOT_FOUND`. Invocation and preflight instead
    /// reject those malformed lists with a [`BoundaryFailure`].
    pub fn select<P: CanActOnKind>(
        &self,
        provider: &P,
        choice: &BindingChoice,
    ) -> Result<Binding, InvocationError> {
        self.select_address(provider, &choice.address(&self.operation))
    }
    fn select_address<P: CanActOnKind>(
        &self,
        provider: &P,
        address: &OperationAddress,
    ) -> Result<Binding, InvocationError> {
        let binding = select(provider, &self.interface, address)?;
        if binding.operation_key() == self.operation {
            Ok(binding)
        } else {
            Err(InvocationError::binding_not_found())
        }
    }
    /// Consume this owner into one output-driven invocation. Selection is performed
    /// now from the retained snapshot. A Send V, Sync P and Send P::Invoke yield a
    /// Send driver even when V is not Sync and the original E is neither Send nor Sync.
    /// # Errors
    /// Rejects malformed local binding choice; selection failures become terminals.
    pub fn invoke<'a, P: BindingInvoker + CanActOnKind>(
        self,
        provider: &'a P,
        choice: BindingChoice,
        context: Option<Context>,
        control: CancellationToken,
    ) -> Result<
        Invocation<impl Future<Output = Result<(), InvocationError>> + 'a + use<'a, P, V>>,
        BoundaryFailure,
    >
    where
        V: 'a,
    {
        let request = OperationRequest {
            interface: self.interface.clone(),
            address: choice.address(&self.operation),
            context,
        };
        request.admit()?;
        let selected = self
            .select_address(provider, &request.address)
            .map(|binding| BindingRequest {
                interface: request.interface,
                binding: binding.key().to_owned(),
                context: request.context,
            });
        let binding = selected
            .as_ref()
            .ok()
            .map(|request| request.binding.clone());
        let schemas = self.schemas;
        let detail = self.detail;
        let shared = Shared::new(self.limits, schemas.each_ref().map(Option::is_some));
        let io = ProviderIo::new(shared.clone());
        let local = shared.control();
        let future = drive(
            move || Ok(provider.handle_invoke(selected?, io, local)),
            move |direction, value, control| {
                let index = match direction {
                    Direction::Input => 0,
                    Direction::Output => 1,
                };
                evaluate(
                    schemas[index].as_ref().expect("declared direction"),
                    direction,
                    value,
                    detail,
                    control,
                )
            },
            control,
            shared.clone(),
        );
        let invocation = Invocation::from_parts(shared, future);
        Ok(match binding {
            Some(binding) => invocation.with_selected_binding(binding),
            None => invocation,
        })
    }
}
