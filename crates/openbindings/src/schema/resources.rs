//! Explicit external schemas, with immutable identity and lifetime boundaries.
#[path = "resources_retained.rs"]
mod retained;
use crate::{document::DocumentInner, schema::references::SchemaSpace, *};
use openbindings_internal_json::allocation::tree;
use openbindings_internal_schema::preparation::Scratch;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::{Arc, Mutex, OnceLock, PoisonError, Weak},
};
#[derive(Clone)]
/// An explicit immutable schema resource associated with its retrieval identity. Supplying it performs no I/O.
pub struct ExternalSchema {
    /// Absolute retrieval URI without a nonempty fragment; [`ExternalSchemas::new`] validates and normalizes identity.
    pub uri: String,
    /// Exact resource JSON retained by its set; duplicate-member resources are refused.
    pub document: JsonValue,
}
/// Immutable caller-supplied resources for external references (OpenBindings §7.4). Separate sets can use the same URI
/// for different snapshots; this is not a process-wide registry or an acquirer.
/// Clones share storage, including the identity index built by [`Self::new`].
/// [`EvaluationRequest::environment`] reads that index, and the resolution
/// space it assembles for a nonempty set and a document revision is cached with
/// the set while both are alive. Dropping either releases that cache entry;
/// independently retained environments and prepared schemas keep the original
/// sources they need. Supplied roots share one resolution space owned by the
/// immutable set. Each preparation checks its requested footprint limits,
/// including supplied resources that the selected schema never reaches.
#[derive(Clone, Default)]
pub struct ExternalSchemas {
    inner: Arc<ExternalSchemasInner>,
}
#[derive(Default)]
pub(crate) struct ExternalSchemasInner {
    resources: Vec<ExternalSchema>,
    input_policy: openbindings_internal_schema::Supplied,
    // One space per live revision this set was prepared with. A revision's
    // entry leaves when the revision is dropped; all leave with the set.
    spaces: Mutex<Vec<(Weak<DocumentInner>, Arc<SchemaSpace>)>>,
    supplied_space: OnceLock<Arc<SchemaSpace>>,
}
impl Drop for ExternalSchemasInner {
    fn drop(&mut self) {
        let set: *const Self = self;
        let spaces = std::mem::take(
            self.spaces
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner),
        );
        // Live revisions stop tracking this set; the spaces go with it.
        for (revision, _) in &spaces {
            if let Some(revision) = revision.upgrade() {
                revision.forget_set(set);
            }
        }
    }
}
impl ExternalSchemasInner {
    /// Release the space kept for a revision that is being dropped.
    pub(crate) fn release(&self, document: *const DocumentInner) {
        // Drop the released space after unlocking: it can own large snapshots.
        let released: Vec<_> = {
            let mut spaces = self.spaces.lock().unwrap_or_else(PoisonError::into_inner);
            let (released, kept) = std::mem::take(&mut *spaces)
                .into_iter()
                .partition(|(revision, _)| std::ptr::eq(revision.as_ptr(), document));
            *spaces = kept;
            released
        };
        drop(released);
    }
}
/// Cause of external-schema registration failure, separate from conformance.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExternalSchemaErrorKind {
    /// Retrieval identity is not an absolute URI without a nonempty fragment.
    InvalidIdentity,
    /// A retrieval identity was registered twice.
    RepeatedIdentity,
    /// Exact JSON repeats object members.
    DuplicateMembers,
    /// A configured inventory or identity-expansion bound was reached.
    Limit {
        /// Resource whose bound was reached.
        resource: String,
    },
    /// The caller cancelled registration.
    Cancelled,
}
impl fmt::Debug for ExternalSchemaErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidIdentity => "InvalidIdentity",
            Self::RepeatedIdentity => "RepeatedIdentity",
            Self::DuplicateMembers => "DuplicateMembers",
            Self::Limit { .. } => "Limit { .. }",
            Self::Cancelled => "Cancelled",
        })
    }
}
#[derive(Clone, PartialEq, Eq)]
/// Invalid supplied-resource configuration, separate from schema preparation and value outcomes.
/// Later versions may add fields: read them by name and match with `..`.
#[non_exhaustive]
pub struct ExternalSchemaError {
    /// Structured registration failure; never a schema verdict.
    pub kind: ExternalSchemaErrorKind,
    /// Caller-supplied resource identifier associated with the error; treat it as untrusted display data.
    pub uri: String,
    /// Explanation of the configuration failure; not a schema verdict.
    pub message: String,
}
impl fmt::Display for ExternalSchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match &self.kind {
            ExternalSchemaErrorKind::InvalidIdentity => {
                "external schema identity must be an absolute URI without a nonempty fragment"
            }
            ExternalSchemaErrorKind::RepeatedIdentity => "external schema identity is repeated",
            ExternalSchemaErrorKind::DuplicateMembers => {
                "external schema contains duplicate members"
            }
            ExternalSchemaErrorKind::Limit { resource } => {
                super::evaluation::preparation_limit_text(resource)
            }
            ExternalSchemaErrorKind::Cancelled => "external schema registration was cancelled",
        })
    }
}
impl std::error::Error for ExternalSchemaError {}
impl ExternalSchemas {
    /// Prepare a supplied resource as its own JSON Schema root, with default
    /// preparation limits and no cancellation. The URI is its retrieval identity
    /// for relative references and diagnostics; its own `$id` governs when present.
    /// Other resources in this set remain available without acquisition.
    ///
    /// # Errors
    /// Returns preparation failure, including `ResourceUnavailable` when this
    /// set does not contain the requested retrieval URI. No value is judged.
    pub fn prepare<E: SchemaEvaluator + ?Sized>(
        &self,
        uri: &str,
        evaluator: &E,
    ) -> Result<PreparedSchema<E::Validator>, PreparationFailure> {
        self.prepare_with_control(
            uri,
            evaluator,
            &PreparationLimits::default(),
            &crate::control::NeverCancelled,
        )
    }
    /// Prepare a supplied root with explicit limits and cooperative cancellation.
    /// Cancellation observed as the evaluator finishes prevents returning its
    /// validator. Failed attempts leave this immutable set usable for retries.
    /// Pass [`NeverCancelled`] for explicit limits without cancellation.
    ///
    /// # Errors
    /// Returns preparation failure, separately from every per-value outcome.
    pub fn prepare_with_control<E: SchemaEvaluator + ?Sized>(
        &self,
        uri: &str,
        evaluator: &E,
        limits: &PreparationLimits,
        control: &dyn WorkControl,
    ) -> Result<PreparedSchema<E::Validator>, PreparationFailure> {
        control.check()?;
        let result = openbindings_internal_schema::preparation::Attempt::run(
            limits.max_sdk_work_units,
            limits.max_sdk_reservation_bytes,
            &|| control.is_cancelled(),
            |attempt| {
                let index = self.resource_index(uri, limits.max_identity_bytes, attempt)?;
                // Nested SDK work shares the enclosing allowance. The evaluator
                // receives only the storage allowance left after root lookup;
                // no further SDK storage is reserved after this handoff.
                let remaining = PreparationLimits {
                    max_sdk_reservation_bytes: limits.max_sdk_reservation_bytes
                        - attempt.allocated(),
                    ..*limits
                };
                evaluator.prepare(
                    EvaluationRequest {
                        root: SchemaRoot::Supplied(&self.inner.resources[index].uri),
                        external_schemas: self,
                    },
                    &remaining,
                    control,
                )
            },
        )
        .map_err(PreparationFailure::from)?;
        control.check()?;
        result.map(|validator| PreparedSchema { validator })
    }
    pub(crate) fn resource_index(
        &self,
        uri: &str,
        maximum_identity: usize,
        control: &dyn openbindings_internal_schema::Control,
    ) -> Result<usize, PreparationFailure> {
        control.check()?;
        if uri.len() > maximum_identity {
            return Err(PreparationFailure::new(
                PreparationFailureKind::LimitExceeded {
                    resource: "schema-identity-bytes".into(),
                },
            ));
        }
        let comparisons = self.inner.resources.len().checked_ilog2().unwrap_or(0) as usize + 1;
        control.charge_work(
            uri.len()
                .saturating_add(1)
                .saturating_mul(comparisons.saturating_mul(2).saturating_add(1)),
        )?;
        // Reserve URI normalization scratch and a possible owned failure URI
        // before either can copy caller text.
        let find = |uri: &str| {
            self.inner
                .resources
                .binary_search_by(|r| r.uri.as_str().cmp(uri))
                .ok()
        };
        // Requests passed by prepare already carry the stored spelling.
        if let Some(index) = find(uri) {
            return Ok(index);
        }
        control.charge_allocation(uri.len().saturating_mul(8).saturating_add(256))?;
        let normalized = crate::uri::compared_id(None, uri);
        normalized.and_then(|uri| find(&uri)).ok_or_else(|| {
            PreparationFailure::new(PreparationFailureKind::Resolution {
                cause: ResolutionFailureKind::ResourceUnavailable { uri: uri.into() },
            })
        })
    }
    /// Admit immutable resources without acquisition. Duplicate retrieval spellings
    /// after RFC resolution and empty-fragment removal are configuration errors.
    /// Canonical associations use the library's ordinary URI normalization;
    /// collisions and protected standard identities are retained as input policy
    /// and refuse when reached, without poisoning unrelated schemas.
    ///
    /// # Errors
    /// Returns a resource error if a URI is not absolute or has a nonempty fragment, two resources have the same normalized URI, or a resource contains duplicate members.
    pub fn new(
        resources: impl IntoIterator<Item = ExternalSchema>,
    ) -> Result<Self, ExternalSchemaError> {
        Self::new_with_limits(
            resources,
            &PreparationLimits::default(),
            &crate::control::NeverCancelled,
        )
    }
    /// Register under caller-selected retained-storage, inventory and identity budgets, with
    /// cooperative cancellation. Each distinct root arena is reserved once, before
    /// retaining it; clones share that charge. Charges follow held buffer capacities;
    /// temporary indexes and traversal buffers release their charges when dropped. A yielded value
    /// is already allocated by the caller, so this cannot prevent allocation of
    /// the first rejected item. Failed attempts retain no set.
    ///
    /// # Errors
    /// Returns invalid/duplicate identity, duplicate members, limits, or cancellation.
    pub fn new_with_limits(
        resources: impl IntoIterator<Item = ExternalSchema>,
        limits: &PreparationLimits,
        control: &dyn WorkControl,
    ) -> Result<Self, ExternalSchemaError> {
        openbindings_internal_schema::preparation::Attempt::run(
            limits.max_sdk_work_units,
            limits.max_sdk_reservation_bytes,
            &|| control.is_cancelled(),
            |attempt| Self::register(resources, limits, attempt),
        )
        .map_err(registration_failure)?
    }
    fn register(
        resources: impl IntoIterator<Item = ExternalSchema>,
        limits: &PreparationLimits,
        control: &dyn openbindings_internal_schema::Control,
    ) -> Result<Self, ExternalSchemaError> {
        let staging = Scratch::new(control);
        let owner_storage = Scratch::new(control);
        let mut by_uri = BTreeMap::new();
        let mut retrieval_bytes = 0usize;
        let mut owners = BTreeSet::new();
        for mut resource in resources {
            control
                .charge_work(resource.uri.len().saturating_add(1))
                .map_err(registration_failure)?;
            let normalization = Scratch::new(control);
            openbindings_internal_schema::Control::charge_allocation(
                &normalization,
                resource.uri.len().saturating_mul(8),
            )
            .map_err(registration_failure)?;
            let exceeded = |resource: &str| ExternalSchemaError {
                kind: ExternalSchemaErrorKind::Limit {
                    resource: resource.into(),
                },
                uri: String::new(),
                message: "external schema registration exceeds its configured budget".into(),
            };
            if by_uri.len() >= limits.max_schema_nodes {
                return Err(exceeded("schema-nodes"));
            }
            retrieval_bytes = retrieval_bytes
                .checked_add(resource.uri.len())
                .filter(|bytes| *bytes <= limits.max_identity_bytes)
                .ok_or_else(|| exceeded("schema-identity-bytes"))?;
            control.check().map_err(registration_failure)?;
            let invalid = |message: &str| ExternalSchemaError {
                kind: ExternalSchemaErrorKind::InvalidIdentity,
                uri: resource.uri.clone(),
                message: message.into(),
            };
            if !crate::uri::absolute(&resource.uri)
                || crate::uri::fragment(&resource.uri).is_some_and(|s| !s.is_empty())
            {
                return Err(invalid(
                    "retrieval URI must be absolute with no nonempty fragment",
                ));
            }
            if resource.document.has_duplicate_names() {
                let mut error = invalid("resource repeats JSON member names");
                error.kind = ExternalSchemaErrorKind::DuplicateMembers;
                return Err(error);
            }
            resource.uri = crate::uri::compared_id(None, &resource.uri)
                .ok_or_else(|| invalid("invalid retrieval URI"))?;
            drop(normalization);
            control
                .charge_allocation(resource.uri.capacity())
                .map_err(registration_failure)?;
            resource.document =
                retained_resource(resource.document, &mut owners, control, &owner_storage)?;
            let count = by_uri.len();
            openbindings_internal_schema::Control::charge_allocation(
                &staging,
                tree(count + 1, size_of::<String>(), size_of::<ExternalSchema>())
                    - tree(count, size_of::<String>(), size_of::<ExternalSchema>())
                    + resource.uri.len(),
            )
            .map_err(registration_failure)?;
            let uri = resource.uri.clone();
            if let std::collections::btree_map::Entry::Vacant(entry) = by_uri.entry(uri) {
                entry.insert(resource);
            } else {
                let uri = resource.uri;
                return Err(ExternalSchemaError {
                    kind: ExternalSchemaErrorKind::RepeatedIdentity,
                    uri,
                    message: "duplicate retrieval URI".into(),
                });
            }
        }
        let count = by_uri.len();
        control
            .charge_allocation(count * size_of::<ExternalSchema>())
            .map_err(registration_failure)?;
        let mut resources = Vec::with_capacity(count);
        resources.extend(by_uri.into_values());
        drop(staging);
        drop(owners);
        drop(owner_storage);
        let input_policy = openbindings_internal_schema::Supplied::new_bounded(
            resources
                .iter()
                .map(|r| openbindings_internal_schema::ProjectedResource {
                    uri: r.uri.clone(),
                    document: r.document.clone(),
                }),
            limits.max_schema_nodes,
            limits.max_identity_bytes,
            control,
        )
        .map_err(registration_failure)?;
        control
            .charge_allocation(size_of::<ExternalSchemasInner>() + 2 * size_of::<usize>())
            .map_err(registration_failure)?;
        Ok(Self {
            inner: Arc::new(ExternalSchemasInner {
                resources,
                input_policy,
                spaces: Mutex::default(),
                supplied_space: OnceLock::new(),
            }),
        })
    }
    /// Borrow supplied resources in deterministic normalized-URI order; no allocation or acquisition.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &ExternalSchema> {
        self.inner.resources.iter()
    }
    /// Locate a schema location in one of these resources: the node its
    /// pointer names in the resource with its URI, with line and UTF-8 byte column in
    /// that resource's own text. A resource built from a subtree of a larger
    /// value is admitted as its own text, so its coordinates count from the
    /// subtree's start, where [`JsonValue::locate`] on that subtree counts in
    /// the whole text it was parsed from. `None` for a document location, a
    /// URI this set does not hold (such as a packaged meta-schema's), or a
    /// pointer that names no node. Positions are computed on this call.
    pub fn locate(&self, at: &SchemaOrigin) -> Option<SourceLocation> {
        let uri = at.retrieval_uri.as_deref()?;
        let resources = &self.inner.resources;
        let found = resources
            .binary_search_by(|resource| resource.uri.as_str().cmp(uri))
            .ok()?;
        resources[found].document.locate(&at.pointer)
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.inner.resources.is_empty()
    }
    pub(crate) fn supplied_space(
        &self,
        maximum_nodes: usize,
        maximum_identity: usize,
        control: &dyn openbindings_internal_schema::Control,
    ) -> Result<Arc<SchemaSpace>, openbindings_internal_schema::Failure> {
        if let Some(space) = self.inner.supplied_space.get() {
            space.check_inventory_limits(maximum_nodes, maximum_identity, control)?;
            return Ok(space.clone());
        }
        // Build without a lock. Only complete spaces are published; a failed
        // attempt leaves retries independent and a concurrent winner is reused.
        let built = Arc::new(SchemaSpace::supplied_bounded(
            self,
            maximum_nodes,
            maximum_identity,
            control,
        )?);
        let _ = self.inner.supplied_space.set(built);
        Ok(self
            .inner
            .supplied_space
            .get()
            .expect("completed space")
            .clone())
    }
    /// The space kept for this set and a live revision, if one was assembled.
    pub(crate) fn kept_space(&self, document: &Arc<DocumentInner>) -> Option<Arc<SchemaSpace>> {
        let spaces = self
            .inner
            .spaces
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        spaces
            .iter()
            .find(|(revision, _)| std::ptr::eq(revision.as_ptr(), Arc::as_ptr(document)))
            .map(|(_, space)| space.clone())
    }
    /// Keep `space` for this set and a live revision; when a concurrent
    /// preparation kept one first, that space wins and is returned.
    pub(crate) fn keep_space(
        &self,
        document: &Arc<DocumentInner>,
        space: Arc<SchemaSpace>,
    ) -> Arc<SchemaSpace> {
        let mut spaces = self
            .inner
            .spaces
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((_, kept)) = spaces
            .iter()
            .find(|(revision, _)| std::ptr::eq(revision.as_ptr(), Arc::as_ptr(document)))
        {
            return kept.clone();
        }
        spaces.push((Arc::downgrade(document), space.clone()));
        space
    }
    pub(crate) fn downgrade(&self) -> Weak<ExternalSchemasInner> {
        Arc::downgrade(&self.inner)
    }
    #[cfg(test)]
    pub(crate) fn kept_spaces(&self) -> usize {
        self.inner.spaces.lock().unwrap().len()
    }
}

// The default evaluator reuses the identity index built in `ExternalSchemas::new`
// rather than admitting the resources again on every preparation.
impl openbindings_internal_schema::SuppliedSet for ExternalSchemas {
    fn supplied(&self) -> &openbindings_internal_schema::Supplied {
        &self.inner.input_policy
    }
}

impl std::fmt::Debug for ExternalSchema {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalSchema").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for ExternalSchemas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalSchemas")
            .field("resources", &self.inner.resources.len())
            .finish_non_exhaustive()
    }
}

fn registration_failure(failure: openbindings_internal_schema::Failure) -> ExternalSchemaError {
    ExternalSchemaError {
        kind: if failure.reason == openbindings_internal_schema::FailureReason::Cancelled {
            ExternalSchemaErrorKind::Cancelled
        } else {
            ExternalSchemaErrorKind::Limit {
                resource: failure.code.into_owned(),
            }
        },
        uri: String::new(),
        message: failure.message.into_owned(),
    }
}

impl std::fmt::Debug for ExternalSchemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reason = match self.message.as_str() {
            "retrieval URI must be absolute with no nonempty fragment" => {
                "retrieval URI must be absolute with no nonempty fragment"
            }
            "resource repeats JSON member names" => "resource repeats JSON member names",
            "invalid retrieval URI" => "invalid retrieval URI",
            "duplicate retrieval URI" => "duplicate retrieval URI",
            _ => "<redacted>",
        };
        f.debug_struct("ExternalSchemaError")
            .field("reason", &reason)
            .finish_non_exhaustive()
    }
}

// Root clones share an immutable arena; selected subtrees are rebased
// so registration never pins an otherwise unrelated parent document.
fn retained_resource(
    value: JsonValue,
    owners: &mut BTreeSet<usize>,
    control: &dyn openbindings_internal_schema::Control,
    owner_storage: &dyn openbindings_internal_schema::Control,
) -> Result<JsonValue, ExternalSchemaError> {
    use openbindings_internal_json::backend;
    if backend::native_selection(value.view()) {
        return detached_resource(value.view(), owners, control, owner_storage);
    }
    let scratch = if backend::node_id(&value) == 0 {
        0
    } else {
        // Work is the selected token's span, read from its node alone.
        control
            .charge_work(backend::byte_range(value.view()).len())
            .map_err(registration_failure)?;
        let bytes = backend::retained_reservation(&value);
        control
            .charge_allocation(bytes)
            .map_err(registration_failure)?;
        bytes
    };
    let value = backend::standalone(value);
    control.release_allocation(scratch);
    let owner = backend::occurrence(value.view()).0;
    if !owners.contains(&owner) {
        control
            .charge_allocation(backend::retained_bytes(&value))
            .map_err(registration_failure)?;
        owner_storage
            .charge_allocation(
                tree(owners.len() + 1, size_of::<usize>(), 0)
                    - tree(owners.len(), size_of::<usize>(), 0),
            )
            .map_err(registration_failure)?;
        owners.insert(owner);
    }
    Ok(value)
}

// A native selection is copied by the native builder into an owner of its
// own, reading neither its parent nor any JSON text. Its work is its selected
// byte range, and its checked reservation is made before it is walked or
// built. That reservation bounds the build's peak and the new owner. Once
// built, only the owner's retained reservation stays charged: reading the
// owner stores nothing more, and JSON or Base64 a caller asks for is the
// caller's own. The snapshot has checked that it lies within what was
// reserved, so the rest is released rather than charged again.
fn detached_resource(
    value: openbindings_internal_json::JsonRef<'_>,
    owners: &mut BTreeSet<usize>,
    control: &dyn openbindings_internal_schema::Control,
    owner_storage: &dyn openbindings_internal_schema::Control,
) -> Result<JsonValue, ExternalSchemaError> {
    use openbindings_internal_json::backend::{self, SnapshotError};
    control
        .charge_work(backend::byte_range(value).len())
        .map_err(registration_failure)?;
    // An overflowing measure is refused as an unaffordable reservation.
    let reserved = backend::operation_reservation(value).unwrap_or(usize::MAX);
    control
        .charge_allocation(reserved)
        .map_err(registration_failure)?;
    // The selection was admitted with its parent; only storage bounds the copy.
    let mut admitted = openbindings_internal_json::JsonLimits::default();
    admitted.max_bytes = usize::MAX;
    admitted.max_depth = usize::MAX;
    admitted.max_nodes = u32::MAX as usize;
    let value = match backend::operation_snapshot(value, admitted, reserved) {
        Ok(value) => value,
        Err(error) => {
            control.release_allocation(reserved);
            return Err(ExternalSchemaError {
                kind: ExternalSchemaErrorKind::Limit {
                    resource: match error {
                        SnapshotError::Storage => "preparation-sdk-reservation-bytes",
                        _ => "schema-resource-detachment",
                    }
                    .into(),
                },
                uri: String::new(),
                message: "external schema registration could not detach the selected resource"
                    .into(),
            });
        }
    };
    let kept = backend::retained_reservation(&value);
    control.release_allocation(reserved.saturating_sub(kept));
    // The new owner is unique; it is charged only beyond what stays charged.
    let owner = backend::occurrence(value.view()).0;
    if !owners.contains(&owner) {
        control
            .charge_allocation(backend::retained_bytes(&value).saturating_sub(kept))
            .map_err(registration_failure)?;
        owner_storage
            .charge_allocation(
                tree(owners.len() + 1, size_of::<usize>(), 0)
                    - tree(owners.len(), size_of::<usize>(), 0),
            )
            .map_err(registration_failure)?;
        owners.insert(owner);
    }
    Ok(value)
}
