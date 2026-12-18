//! Lazy resource resolution. Declaration ancestry never interprets carrier members.
use crate::ComparisonFailureKind as FailureKind;
use crate::{ComparisonContext, ComparisonFailure as Failure, SchemaInput, budget::Attempt};
use openbindings::{JsonKind, JsonRef, JsonValue};
use openbindings_internal_json::backend;
use openbindings_internal_schema::{
    canonical_resolved_uri, normalized_hierarchical_uri_text,
    schema_index::{SCHEMA_SELECTORS, SchemaSelector, each_schema_child},
    uri,
};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

#[derive(Clone)]
struct Resource {
    base: Option<String>,
    document: JsonValue,
    origin: usize,
}
#[derive(Default)]
pub(crate) struct Index {
    entries: Vec<Resource>,
    uris: BTreeMap<String, Option<usize>>,
    scopes: BTreeMap<((usize, usize), usize), usize>,
    catalog: bool,
    cataloged: std::collections::BTreeSet<((usize, usize), usize)>,
    local_root: Option<JsonValue>,
    parent: Option<Arc<Mutex<Index>>>,
    imports: BTreeMap<usize, usize>,
    anchors: BTreeMap<(usize, String), Option<JsonValue>>,
    anchored: std::collections::BTreeSet<usize>,
}
#[derive(Clone)]
pub(crate) struct Resources {
    index: Arc<Mutex<Index>>,
    side: crate::ComparisonSide,
    context: ComparisonContext,
}
fn set_bytes<K>(values: &std::collections::BTreeSet<K>) -> usize {
    // Same occupancy estimate as backend::btree_bytes, with no mapped value.
    let nodes = if values.is_empty() {
        0
    } else {
        1 + values.len().saturating_sub(11).div_ceil(8)
    };
    nodes * (16 + 11 * size_of::<K>() + 2 * size_of::<usize>())
}
// Keep the resolved spelling for relative references and source coordinates;
// only the lookup key uses the evaluator's URI equivalence.
fn identity(text: &str, attempt: &mut Attempt<'_>) -> Result<(String, String), Failure> {
    attempt.work(text.len().saturating_mul(8).saturating_add(1))?;
    attempt.allocate(text.len().saturating_mul(8).saturating_add(128))?;
    if !uri::absolute(text) || uri::fragment(text).is_some_and(|f| !f.is_empty()) {
        return Err(Failure::from(FailureKind::InvalidReference));
    }
    let base = uri::compared_id(None, text).ok_or(FailureKind::InvalidReference)?;
    let name = canonical_resolved_uri(&base).ok_or(FailureKind::InvalidReference)?;
    Ok((base, name))
}
fn same(
    a: &ComparisonContext,
    b: &ComparisonContext,
    attempt: &mut Attempt<'_>,
) -> Result<bool, Failure> {
    attempt.work(1)?;
    if Arc::ptr_eq(&a.data, &b.data) {
        return Ok(true);
    }
    if backend::occurrence(a.data.document.view()) != backend::occurrence(b.data.document.view()) {
        return Ok(false);
    }
    attempt.work(
        a.data
            .base
            .as_ref()
            .map_or(0, String::len)
            .saturating_add(b.data.base.as_ref().map_or(0, String::len))
            .saturating_add(1),
    )?;
    if a.data.base != b.data.base || a.data.resources.len() != b.data.resources.len() {
        return Ok(false);
    }
    for ((u, a), (v, b)) in a.data.resources.iter().zip(&b.data.resources) {
        attempt.work(u.len().saturating_add(v.len()).saturating_add(1))?;
        if u != v || backend::occurrence(a.view()) != backend::occurrence(b.view()) {
            return Ok(false);
        }
    }
    Ok(true)
}
impl Resources {
    pub(crate) fn identity(&self) -> usize {
        Arc::as_ptr(&self.index) as usize
    }
    pub(crate) fn new(
        input: &SchemaInput,
        side: crate::ComparisonSide,
        attempt: &mut Attempt<'_>,
    ) -> Result<Self, Failure> {
        // A call canonicalizes independently constructed inputs for the same root.
        let context = &input.context;
        if context.data.unsupported_embedding {
            attempt.check()?;
            return Err(Failure::from(FailureKind::UnsupportedCapability).with_side(side));
        }
        let mut index = context.index.clone();
        for position in 0..attempt.contexts.len() {
            let known = attempt.contexts[position].clone();
            if same(&known, context, attempt)? {
                index = known.index;
                break;
            }
        }
        if !attempt
            .contexts
            .iter()
            .any(|c| Arc::ptr_eq(&c.index, &index))
        {
            attempt.retain(2 * std::mem::size_of::<ComparisonContext>())?;
            attempt.contexts.push(context.clone());
        }
        let result = Self {
            index,
            side,
            context: context.clone(),
        };
        result
            .index
            .lock()
            .expect("comparison index")
            .setup(context, attempt)
            .map_err(|e| e.with_side(side))?;
        match contained_selection(context.document().view(), input.schema.view(), attempt)? {
            Some(true) => return Ok(result),
            Some(false) => {
                return Err(Failure::from(FailureKind::NotContainedSchema).with_side(side));
            }
            None => {}
        }
        let mut top = input.schema.view();
        while !context_roots(context)
            .any(|root| backend::occurrence(root.view()) == backend::occurrence(top))
            && let Some(parent) = enclosing(top)
        {
            attempt.work(1)?;
            top = parent;
        }
        let configured = context_roots(context)
            .enumerate()
            .any(|(position, root)| configured_top(root.view(), top, position == 0));
        if configured {
            return Ok(result);
        }
        let key = (result.identity(), backend::occurrence(top));
        attempt.work(attempt.local_resources.len().saturating_add(1))?;
        for (index, node, resources) in &attempt.local_resources {
            if (*index, *node) == key {
                return Ok(Self {
                    index: resources.index.clone(),
                    side,
                    context: context.clone(),
                });
            }
        }
        // A selection outside configured schema positions layers its declarations
        // over the configured index without copying or retaining cache history.
        let mut local = Index::default();
        local
            .setup(context, attempt)
            .map_err(|e| e.with_side(side))?;
        local.local_root = Some(top.to_owned());
        local.parent = Some(result.index.clone());
        for scope in 1..local.entries.len() {
            attempt.retain(256)?;
            local.imports.insert(scope, scope);
        }
        let result = Self {
            index: Arc::new(Mutex::new(local)),
            side,
            context: context.clone(),
        };
        attempt.retain(2 * std::mem::size_of::<(usize, (usize, usize), Self)>())?;
        attempt.local_resources.push((key.0, key.1, result.clone()));
        Ok(result)
    }

    pub(crate) fn enter(
        &mut self,
        schema: JsonRef<'_>,
        fallback: usize,
        attempt: &mut Attempt<'_>,
    ) -> Result<usize, Failure> {
        self.index
            .lock()
            .expect("comparison index")
            .enter(schema, fallback, 0, attempt)
            .map_err(|e| e.with_side(self.side))
    }
    pub(crate) fn resolve(
        &self,
        scope: usize,
        reference: JsonRef<'_>,
        attempt: &mut Attempt<'_>,
    ) -> Result<(JsonValue, usize), Failure> {
        let mut index = self.index.lock().expect("comparison index");
        index.resolve(scope, reference, attempt).map_err(|e| {
            index
                .locate_failure(e, reference, scope, attempt)
                .with_side(self.side)
        })
    }
    /// The schema declaring `$dynamicAnchor` `name` in the resource at `scope`,
    /// if that resource declares one. `fragment` is the plain name as written.
    pub(crate) fn dynamic_anchor(
        &self,
        scope: usize,
        fragment: &str,
        name: &str,
        attempt: &mut Attempt<'_>,
    ) -> Result<Option<(JsonValue, usize)>, Failure> {
        self.index
            .lock()
            .expect("comparison index")
            .dynamic_anchor(scope, fragment, name, attempt)
            .map_err(|e| e.with_side(self.side))
    }
    // The origin distinguishes document-contained positions from external ones.
    // Walk JSON ancestry, including opaque members, so selected positions and
    // embedded resources inherit their containing resource's dialect.
    pub(crate) fn foreign(
        &self,
        schema: JsonRef<'_>,
        scope: usize,
        depth: usize,
        attempt: &mut Attempt<'_>,
    ) -> Result<Option<crate::value::Value>, Failure> {
        let index = self.index.lock().expect("comparison index");
        let entry = &index.entries[scope];
        let root = index.entries[entry.origin].document.view();
        let obi = entry.origin == 0 && is_obi(root);
        if obi && index.local_root.is_none() {
            return Ok(None);
        }
        use openbindings_internal_schema::dialect::Dialect;
        let mut ancestors = attempt.vector(1)?;
        let mut node = schema;
        loop {
            attempt.depth(ancestors.len())?;
            attempt.work(1)?;
            attempt.allocate(2 * std::mem::size_of::<JsonRef<'_>>())?;
            ancestors.push(node);
            if backend::occurrence(node) == backend::occurrence(root) {
                break;
            }
            let Some(parent) = backend::parent(node) else {
                break;
            };
            node = parent;
        }
        // A detached selection can resolve back into the configured document.
        if obi && backend::occurrence(node) == backend::occurrence(root) {
            return Ok(None);
        }
        let root = node;
        let mut dialect = None;
        let mut assigned = Some(Dialect::Draft202012);
        for node in ancestors.into_iter().rev() {
            attempt.work(1)?;
            let root = backend::occurrence(node) == backend::occurrence(root);
            let id = node.get("$id").and_then(|v| v.as_str());
            // A declaration changes dialect only at a schema resource root.
            // Schema-map entries named $id are schemas, not identifiers.
            // Draft-07 reference objects suppress their sibling declarations;
            // fragment-only draft-07 identifiers do not introduce resources.
            let resource = root
                || (id.is_some()
                    && !assigned.is_some_and(|d| d.reference_object(node))
                    && !(assigned == Some(Dialect::Draft7)
                        && id.is_some_and(|s| s.starts_with('#'))));
            if resource && let Some(declared) = node.get("$schema") {
                dialect = Some(declared);
                assigned = declared.as_str().as_deref().and_then(Dialect::from_uri);
            }
            if assigned.is_none_or(|d| d.reference_object(node)) {
                break;
            }
        }
        let Some(dialect) = dialect else {
            return Ok(None);
        };
        if assigned == Some(Dialect::Draft202012) {
            return Ok(None);
        }
        let mut context = crate::value::Object::new();
        for (uri, resource) in &self.context.data.resources {
            let name = crate::value::literal(uri, attempt)?;
            let value = crate::value::import(resource.view(), depth + 1, attempt)?;
            crate::value::insert(&mut context, name, value, attempt)?;
        }
        let mut parts = attempt.vector(5)?;
        parts.push(crate::value::import(schema, depth + 1, attempt)?);
        parts.push(crate::value::import(dialect, depth + 1, attempt)?);
        parts.push(crate::value::Value::Object(context));
        // Local targets and relative references can depend on this frame too.
        parts.push(crate::value::import(
            self.context.data.document.view(),
            depth + 1,
            attempt,
        )?);
        if let Some(base) = &self.context.data.base {
            parts.push(crate::value::Value::String(crate::value::literal(
                base, attempt,
            )?));
        }
        attempt.allocate(std::mem::size_of::<crate::value::Value>())?;
        Ok(Some(crate::value::Value::Foreign(Box::new(
            crate::value::Value::Array(parts),
        ))))
    }

    pub(crate) fn locate_failure(
        &self,
        failure: Failure,
        value: JsonRef<'_>,
        scope: usize,
        attempt: &mut Attempt<'_>,
    ) -> Failure {
        if !failure.needs_origin() {
            return failure.with_side(self.side);
        }
        self.index
            .lock()
            .expect("comparison index")
            .locate_failure(failure, value, scope, attempt)
            .with_side(self.side)
    }
    pub(crate) fn context<'a>(
        &self,
        scope: usize,
        schema: JsonRef<'a>,
        spelling: Cow<'a, str>,
        attempt: &mut Attempt<'_>,
    ) -> Result<crate::ReferenceContext<'a>, Failure> {
        let mut index = self.index.lock().expect("comparison index");
        let token = schema
            .get("$ref")
            .filter(|v| v.as_str().as_deref() == Some(&*spelling))
            .or_else(|| schema.get("$dynamicRef"))
            .expect("reference context");
        let target = index
            .resolve(scope, token, attempt)
            .map(|(v, _)| v)
            .map_err(|e| {
                index
                    .locate_failure(e, token, scope, attempt)
                    .with_side(self.side)
            });
        if let Err(e) = &target
            && e.is_global()
        {
            return Err(e.clone());
        }
        let entry = &index.entries[scope];
        attempt.allocate(entry.base.as_ref().map_or(0, String::len))?;
        Ok(crate::ReferenceContext {
            spelling,
            schema,
            resource: entry.document.clone(),
            base: entry.base.clone(),
            target,
        })
    }
}
fn context_roots(context: &ComparisonContext) -> impl Iterator<Item = &JsonValue> {
    std::iter::once(&context.data.document)
        .chain(context.data.resources.iter().map(|(_, value)| value))
}
fn is_obi(root: JsonRef<'_>) -> bool {
    root.get("openbindings").is_some() && root.get("operations").is_some()
}
// Only a recognized schema edge can make an enclosing value a schema. In
// particular /schemas/X and /operations/X/input stop before their carrier root.
fn enclosing(schema: JsonRef<'_>) -> Option<JsonRef<'_>> {
    let parent = backend::parent(schema)?;
    if let Some(name) = backend::member_name(schema).and_then(|n| n.as_str())
        && SCHEMA_SELECTORS
            .iter()
            .any(|(k, s)| *k == name && *s == SchemaSelector::Direct)
    {
        return Some(parent);
    }
    let keyword = backend::member_name(parent)?.as_str()?;
    let grandparent = backend::parent(parent)?;
    SCHEMA_SELECTORS
        .iter()
        .any(|(k, s)| {
            *k == keyword
                && match s {
                    SchemaSelector::Map | SchemaSelector::MapOrStringArray => {
                        parent.kind() == JsonKind::Object
                    }
                    SchemaSelector::Array => parent.kind() == JsonKind::Array,
                    SchemaSelector::Direct => false,
                }
        })
        .then_some(grandparent)
}
pub(crate) fn configured_top(root: JsonRef<'_>, top: JsonRef<'_>, obi: bool) -> bool {
    let same = |a, b| backend::occurrence(a) == backend::occurrence(b);
    if !obi || !is_obi(root) {
        return same(root, top);
    }
    let Some(parent) = backend::parent(top) else {
        return false;
    };
    if root
        .get("schemas")
        .is_some_and(|schemas| same(schemas, parent))
    {
        return true;
    }
    matches!(
        backend::member_name(top)
            .and_then(|v| v.as_str())
            .as_deref(),
        Some("input" | "output")
    ) && backend::parent(parent)
        .is_some_and(|operations| root.get("operations").is_some_and(|v| same(v, operations)))
}
impl Index {
    /// Additional storage of a context's persistent index. Every JSON value
    /// here shares a configured source arena, counted by ComparisonContext.
    pub(crate) fn retained_bytes(&self) -> usize {
        use backend::{btree_bytes, vec_bytes};
        // Detached selections have call-local indexes, never context indexes.
        debug_assert!(self.local_root.is_none() && self.parent.is_none());
        vec_bytes(&self.entries)
            + btree_bytes(&self.uris)
            + btree_bytes(&self.scopes)
            + set_bytes(&self.cataloged)
            + btree_bytes(&self.imports)
            + btree_bytes(&self.anchors)
            + set_bytes(&self.anchored)
            + self
                .entries
                .iter()
                .map(|entry| entry.base.as_ref().map_or(0, String::capacity))
                .sum::<usize>()
            + self.uris.keys().map(String::capacity).sum::<usize>()
            + self
                .anchors
                .keys()
                .map(|(_, anchor)| anchor.capacity())
                .sum::<usize>()
    }

    fn locate_failure(
        &self,
        mut failure: Failure,
        value: JsonRef<'_>,
        scope: usize,
        attempt: &mut Attempt<'_>,
    ) -> Failure {
        if !failure.needs_origin() {
            return failure;
        }
        // Preserve the first failing coordinate even when its pointer cannot be
        // retained. Unwinding must not substitute a shorter referring location.
        failure.mark_origin_attempted();
        let Some(entry) = self.entries.get(scope) else {
            return failure;
        };
        let source = &self.entries[entry.origin];
        let Some(size) =
            backend::relative_pointer_size(value, source.document.view(), 8 * 1024 * 1024)
        else {
            return failure;
        };
        // A supplied subtree is its own source frame. Nested $id changes the
        // resolution base, never this retrieval identity or pointer frame.
        let uri = (entry.origin != 0)
            .then_some(source.base.as_deref())
            .flatten();
        let bytes = size
            .saturating_add(uri.map_or(0, str::len))
            .saturating_add(256);
        if let Err(limit) = attempt.allocate(bytes) {
            return limit;
        }
        failure.located(
            openbindings::SchemaOrigin::new(
                uri.map(str::to_owned),
                backend::relative_pointer(value, source.document.view()),
            ),
            bytes,
        )
    }

    fn setup(
        &mut self,
        context: &ComparisonContext,
        attempt: &mut Attempt<'_>,
    ) -> Result<(), Failure> {
        if !self.entries.is_empty() {
            return attempt.check();
        }
        let count = context.data.resources.len().saturating_add(1);
        attempt.retain(count.saturating_mul(std::mem::size_of::<Resource>()))?;
        let mut entries = Vec::with_capacity(count);
        let initial = context
            .data
            .base
            .as_deref()
            .filter(|_| !is_obi(context.data.document.view()))
            .map(|s| identity(s, attempt))
            .transpose()?;
        entries.push(Resource {
            base: initial.as_ref().map(|(base, _)| base.clone()),
            document: context.data.document.clone(),
            origin: 0,
        });
        let mut uris = BTreeMap::new();
        // ExternalSchemas rejects repeated spelling-preserving retrieval IDs at
        // registration. Canonical alias conflicts are refused only when reached.
        let mut retrievals = std::collections::BTreeSet::new();
        if let Some((base, name)) = initial {
            attempt.retain(base.len().saturating_add(name.len()).saturating_add(2048))?;
            uris.insert(name, Some(0));
            retrievals.insert(base);
        }
        for (retrieval, document) in &context.data.resources {
            let (base, name) = identity(retrieval, attempt)?;
            attempt.work(
                base.len()
                    .max(name.len())
                    .saturating_add(1)
                    .saturating_mul(uris.len().saturating_add(1).ilog2() as usize + 1)
                    .saturating_mul(12),
            )?;
            attempt.retain(base.len().saturating_add(name.len()).saturating_add(2048))?;
            if !retrievals.insert(base.clone()) {
                return Err(Failure::from(FailureKind::InvalidReference));
            }
            uris.entry(name)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(entries.len()));
            entries.push(Resource {
                base: Some(base),
                document: document.clone(),
                origin: entries.len(),
            });
        }
        attempt.check()?;
        self.entries = entries;
        self.uris = uris;
        Ok(())
    }
    fn enter(
        &mut self,
        schema: JsonRef<'_>,
        fallback: usize,
        depth: usize,
        attempt: &mut Attempt<'_>,
    ) -> Result<usize, Failure> {
        self.enter_inner(schema, fallback, depth, attempt)
            .map_err(|e| self.locate_failure(e, schema, fallback, attempt))
    }
    fn enter_inner(
        &mut self,
        schema: JsonRef<'_>,
        fallback: usize,
        depth: usize,
        attempt: &mut Attempt<'_>,
    ) -> Result<usize, Failure> {
        attempt.depth(depth)?;
        if fallback != 0
            && let Some(parent) = self.parent.clone()
        {
            attempt.work(self.imports.len().saturating_add(1))?;
            if let Some(parent_scope) = self
                .imports
                .iter()
                .find_map(|(p, local)| (*local == fallback).then_some(*p))
            {
                let mut parent = parent.lock().expect("comparison index");
                let scope = parent.enter(schema, parent_scope, depth, attempt)?;
                return self.import(&parent, scope, attempt);
            }
        }
        let node = backend::occurrence(schema);
        let origin = self.entries[fallback].origin;
        let key = (node, origin);
        attempt.work(self.scopes.len().saturating_add(1).ilog2() as usize + 1)?;
        if let Some(scope) = self.scopes.get(&key) {
            return Ok(*scope);
        }
        let mut scope = fallback;
        if backend::occurrence(self.entries[fallback].document.view()) != node
            && let Some(parent) = enclosing(schema)
        {
            scope = self.enter(parent, fallback, depth + 1, attempt)?;
        }
        let mut top = schema;
        let root = self.entries[origin].document.view();
        while backend::occurrence(top) != backend::occurrence(root)
            && let Some(parent) = enclosing(top)
        {
            attempt.work(1)?;
            top = parent;
        }
        if configured_top(root, top, origin == 0)
            || self
                .local_root
                .as_ref()
                .is_some_and(|local| backend::occurrence(local.view()) == backend::occurrence(top))
        {
            scope = self.declare(schema, scope, attempt)?;
        }
        attempt.retain(4 * std::mem::size_of_val(&(key, scope)))?;
        self.scopes.insert(key, scope);
        Ok(scope)
    }
    fn declare(
        &mut self,
        schema: JsonRef<'_>,
        mut scope: usize,
        attempt: &mut Attempt<'_>,
    ) -> Result<usize, Failure> {
        let node = backend::occurrence(schema);
        let origin = self.entries[scope].origin;
        // An embedded resource has already resolved its declaration against
        // its containing base. Reaching its root must not apply a relative $id
        // again against that resource's own resolved base.
        if scope != origin && backend::occurrence(self.entries[scope].document.view()) == node {
            return Ok(scope);
        }
        if let Some(id) = schema.get("$id") {
            let text = id.as_str().ok_or(FailureKind::InvalidReference)?;
            let text = &*text;
            attempt.work(text.len().saturating_mul(8).saturating_add(1))?;
            attempt.allocate(
                text.len()
                    .saturating_add(self.entries[scope].base.as_ref().map_or(0, String::len))
                    .saturating_mul(8)
                    .saturating_add(128),
            )?;
            let resolved = if uri::absolute(text) {
                text.to_owned()
            } else {
                uri::resolve(
                    self.entries[scope]
                        .base
                        .as_deref()
                        .ok_or(FailureKind::InvalidReference)?,
                    text,
                )
                .ok_or(FailureKind::InvalidReference)?
            };
            let (base, name) = identity(&resolved, attempt)?;
            self.uri_work(&name, attempt)?;
            let same_node =
                self.uris.get(&name).copied().flatten().filter(|index| {
                    backend::occurrence(self.entries[*index].document.view()) == node
                });
            if let Some(index) = same_node
                && self.entries[index].base.as_deref() == Some(&base)
            {
                return Ok(index);
            }
            // An already ambiguous URI can include this occurrence. Re-entering
            // it must not publish another declaration after a failed lookup.
            if self.uris.get(&name) == Some(&None) {
                for (index, resource) in self.entries.iter().enumerate() {
                    attempt.work(base.len().saturating_add(1))?;
                    if resource.base.as_deref() == Some(&base)
                        && backend::occurrence(resource.document.view()) == node
                    {
                        return Ok(index);
                    }
                }
            }
            attempt.retain(
                base.len()
                    .saturating_add(name.len())
                    .saturating_add(2048)
                    .saturating_add(2 * std::mem::size_of::<Resource>()),
            )?;
            scope = self.entries.len();
            self.uris
                .entry(name)
                .and_modify(|value| *value = same_node.map(|_| scope))
                .or_insert(Some(scope));
            self.entries.push(Resource {
                base: Some(base),
                document: schema.to_owned(),
                origin,
            });
        }
        Ok(scope)
    }
    fn roots(&self, scope: usize, attempt: &mut Attempt<'_>) -> Result<Vec<JsonValue>, Failure> {
        let root = &self.entries[scope].document;
        let mut roots = attempt.vector(1)?;
        if scope == 0 && self.parent.is_some() {
            roots.push(self.local_root.as_ref().expect("detached root").clone());
        } else if scope == 0 && is_obi(root.view()) {
            if let Some(schemas) = root.get("schemas").and_then(|v| v.members()) {
                for schema in schemas {
                    attempt.allocate(2 * std::mem::size_of::<JsonValue>())?;
                    roots.push(schema.value.to_owned());
                }
            }
            if let Some(operations) = root.get("operations").and_then(|v| v.members()) {
                for operation in operations {
                    for slot in ["input", "output"] {
                        if let Some(schema) = operation.value.get(slot) {
                            attempt.allocate(2 * std::mem::size_of::<JsonValue>())?;
                            roots.push(schema.to_owned());
                        }
                    }
                }
            }
        } else {
            roots.push(root.clone());
        }
        Ok(roots)
    }
    fn children(
        schema: JsonRef<'_>,
        pending: &mut Vec<JsonValue>,
        attempt: &mut Attempt<'_>,
    ) -> Result<(), Failure> {
        attempt.work(
            schema
                .members()
                .map_or(0, |m| m.len())
                .saturating_mul(32)
                .saturating_add(1),
        )?;
        let mut failure = None;
        each_schema_child(schema, |child| {
            if failure.is_none() {
                match attempt.allocate(2 * std::mem::size_of::<JsonValue>()) {
                    Ok(()) => pending.push(child.to_owned()),
                    Err(e) => failure = Some(e),
                }
            }
        });
        failure.map_or(Ok(()), Err)
    }
    fn catalog(&mut self, attempt: &mut Attempt<'_>) -> Result<(), Failure> {
        attempt.scratch(|attempt| self.catalog_scratch(attempt))
    }
    fn catalog_scratch(&mut self, attempt: &mut Attempt<'_>) -> Result<(), Failure> {
        if self.catalog {
            return Ok(());
        }
        // Discovery is transactional: a cancelled scan cannot make a partial
        // URI catalog look like completed successful indexing on the next call.
        for name in self.uris.keys() {
            attempt.work(name.len().saturating_add(1))?;
            attempt.allocate(name.len().saturating_add(2048))?;
        }
        let previous = self.uris.clone();
        let entries = self.entries.len();
        let result = self.catalog_inner(attempt);
        if result.is_err() {
            self.uris = previous;
            self.entries.truncate(entries);
        }
        result
    }
    fn catalog_inner(&mut self, attempt: &mut Attempt<'_>) -> Result<(), Failure> {
        let initial = if self.parent.is_some() {
            1
        } else {
            self.entries.len()
        };
        let mut visited = std::collections::BTreeSet::new();
        for scope in 0..initial {
            let roots = self.roots(scope, attempt)?;
            let mut pending = attempt.vector(roots.len())?;
            pending.extend(roots.into_iter().map(|v| (v, scope)));
            while let Some((schema, inherited)) = pending.pop() {
                let node = (
                    backend::occurrence(schema.view()),
                    self.entries[inherited].origin,
                );
                attempt.work(
                    self.cataloged
                        .len()
                        .saturating_add(visited.len())
                        .saturating_add(1)
                        .ilog2() as usize
                        + 1,
                )?;
                if self.cataloged.contains(&node) || visited.contains(&node) {
                    continue;
                }
                let scope = match self.declare(schema.view(), inherited, attempt) {
                    Ok(scope) => scope,
                    Err(e) if e.is_global() => return Err(e),
                    Err(_) => inherited,
                };
                let mut children = attempt.vector(0)?;
                Self::children(schema.view(), &mut children, attempt)?;
                for child in children {
                    attempt.allocate(2 * std::mem::size_of::<(JsonValue, usize)>())?;
                    pending.push((child, scope));
                }
                attempt.retain(128)?;
                visited.insert(node);
            }
        }
        attempt.check()?;
        self.cataloged.extend(visited);
        self.catalog = true;
        Ok(())
    }
    fn anchors(&mut self, scope: usize, attempt: &mut Attempt<'_>) -> Result<(), Failure> {
        attempt.scratch(|attempt| self.anchors_scratch(scope, attempt))
    }
    fn anchors_scratch(&mut self, scope: usize, attempt: &mut Attempt<'_>) -> Result<(), Failure> {
        if self.anchored.contains(&scope) {
            return Ok(());
        }
        let mut anchors = BTreeMap::new();
        let mut pending = self.roots(scope, attempt)?;
        let root = backend::occurrence(self.entries[scope].document.view());
        while let Some(schema) = pending.pop() {
            if schema.get("$id").is_some() && backend::occurrence(schema.view()) != root {
                continue;
            }
            for key in ["$anchor", "$dynamicAnchor"] {
                if let Some(name) = schema.get(key).and_then(|v| v.as_str()) {
                    let name = &*name;
                    attempt.work(
                        name.len()
                            .saturating_add(1)
                            .saturating_mul(anchors.len().saturating_add(1).ilog2() as usize + 1),
                    )?;
                    attempt.retain(name.len().saturating_add(256))?;
                    // Every declaration counts, including both anchor keywords
                    // on one schema. Ambiguity fails only if selected.
                    anchors
                        .entry((scope, name.to_owned()))
                        .and_modify(|v| *v = None)
                        .or_insert_with(|| Some(schema.clone()));
                }
            }
            Self::children(schema.view(), &mut pending, attempt)?;
        }
        attempt.retain(256)?;
        attempt.check()?;
        self.anchors.extend(anchors);
        self.anchored.insert(scope);
        Ok(())
    }
    fn import(
        &mut self,
        parent: &Index,
        scope: usize,
        attempt: &mut Attempt<'_>,
    ) -> Result<usize, Failure> {
        if let Some(local) = self.imports.get(&scope) {
            return Ok(*local);
        }
        let resource = &parent.entries[scope];
        attempt.retain(
            resource
                .base
                .as_ref()
                .map_or(0, String::len)
                .saturating_add(512),
        )?;
        let local = self.entries.len();
        self.entries.push(resource.clone());
        self.imports.insert(scope, local);
        Ok(local)
    }
    fn parent_target(
        &mut self,
        parent: &mut Index,
        scope: usize,
        fragment: &str,
        attempt: &mut Attempt<'_>,
    ) -> Result<(JsonValue, usize), Failure> {
        let (target, scope) = parent.target(scope, fragment, attempt)?;
        Ok((target, self.import(parent, scope, attempt)?))
    }
    fn target(
        &mut self,
        scope: usize,
        fragment: &str,
        attempt: &mut Attempt<'_>,
    ) -> Result<(JsonValue, usize), Failure> {
        attempt.allocate(fragment.len())?;
        let decoded = uri::decode_fragment(fragment).ok_or(FailureKind::InvalidReference)?;
        if scope == 0
            && let Some(parent) = self.parent.clone()
        {
            let mut parent = parent.lock().expect("comparison index");
            if decoded.is_empty() || decoded.starts_with('/') {
                return self.parent_target(&mut parent, 0, fragment, attempt);
            }
            self.anchors(0, attempt)?;
            parent.anchors(0, attempt)?;
            let key = (0, decoded.clone());
            let own = self.anchors.get(&key);
            let inherited = parent.anchors.get(&key);
            if own.is_some() && inherited.is_some() {
                return Err(Failure::from(FailureKind::InvalidReference));
            }
            if inherited.is_some() {
                return self.parent_target(&mut parent, 0, fragment, attempt);
            }
        }
        let target = if decoded.is_empty() || decoded.starts_with('/') {
            fragment_target(&self.entries[scope].document, &decoded, scope == 0, attempt)?
        } else {
            self.anchors(scope, attempt)?;
            attempt.work(
                decoded
                    .len()
                    .saturating_add(1)
                    .saturating_mul(self.anchors.len().saturating_add(1).ilog2() as usize + 1),
            )?;
            self.anchors
                .get(&(scope, decoded))
                .ok_or(FailureKind::MissingReference)?
                .clone()
                .ok_or(FailureKind::InvalidReference)?
        };
        let scope = self.enter(target.view(), scope, 0, attempt)?;
        Ok((target, scope))
    }
    fn uri_work(&self, name: &str, attempt: &mut Attempt<'_>) -> Result<(), Failure> {
        attempt.work(
            name.len()
                .saturating_add(1)
                .saturating_mul(self.uris.len().saturating_add(1).ilog2() as usize + 1)
                .saturating_mul(12),
        )
    }
    fn lookup(&self, name: &str, attempt: &mut Attempt<'_>) -> Result<Option<usize>, Failure> {
        self.uri_work(name, attempt)?;
        match self.uris.get(name) {
            Some(Some(scope)) => Ok(Some(*scope)),
            Some(None) => Err(Failure::from(FailureKind::InvalidReference)),
            None => Ok(None),
        }
    }
    fn resolve(
        &mut self,
        scope: usize,
        reference: JsonRef<'_>,
        attempt: &mut Attempt<'_>,
    ) -> Result<(JsonValue, usize), Failure> {
        if scope != 0
            && let Some(parent) = self.parent.clone()
            && let Some(parent_scope) = self
                .imports
                .iter()
                .find_map(|(p, local)| (*local == scope).then_some(*p))
        {
            let mut parent = parent.lock().expect("comparison index");
            let (target, target_scope) = parent.resolve(parent_scope, reference, attempt)?;
            return Ok((target, self.import(&parent, target_scope, attempt)?));
        }
        let text = reference.as_str().ok_or(FailureKind::InvalidReference)?;
        let text = &*text;
        attempt.work(text.len().saturating_mul(8).saturating_add(1))?;
        if text.is_empty() {
            return self.target(scope, "", attempt);
        }
        if let Some(fragment) = text.strip_prefix('#') {
            if !uri::valid(text) {
                return Err(Failure::from(FailureKind::InvalidReference));
            }
            return self.target(scope, fragment, attempt);
        }
        let current = &self.entries[scope];
        let bytes = text
            .len()
            .saturating_add(current.base.as_ref().map_or(0, String::len));
        attempt.allocate(bytes.saturating_mul(8).saturating_add(128))?;
        attempt.work(bytes.saturating_mul(8).saturating_add(1))?;
        // Literal dot removal must precede decoding escaped dots. Exclude
        // potential literal dot segments from the absolute normalization shortcut.
        let absolute = (!text.contains("/."))
            .then(|| normalized_hierarchical_uri_text(text))
            .flatten();
        let resolved = absolute
            .or_else(|| {
                let resolved = uri::compared_id(current.base.as_deref(), text)?;
                canonical_resolved_uri(&resolved)
            })
            .ok_or(FailureKind::InvalidReference)?;
        let (resource, fragment) = resolved.split_once('#').unwrap_or((&resolved, ""));
        self.catalog(attempt)?;
        let own = self.lookup(resource, attempt)?;
        if let Some(parent) = self.parent.clone() {
            let mut parent = parent.lock().expect("comparison index");
            parent.catalog(attempt)?;
            if let Some(inherited) = parent.lookup(resource, attempt)? {
                if let Some(own) = own
                    && backend::occurrence(self.entries[own].document.view())
                        != backend::occurrence(parent.entries[inherited].document.view())
                {
                    return Err(Failure::from(FailureKind::InvalidReference));
                }
                return self.parent_target(&mut parent, inherited, fragment, attempt);
            }
        }
        self.target(own.ok_or(FailureKind::MissingReference)?, fragment, attempt)
    }
    // A plain name declared with `$anchor` alone, or not at all, binds nothing
    // dynamically. A name declared twice is ambiguous, as for any reference.
    fn dynamic_anchor(
        &mut self,
        scope: usize,
        fragment: &str,
        name: &str,
        attempt: &mut Attempt<'_>,
    ) -> Result<Option<(JsonValue, usize)>, Failure> {
        if scope != 0
            && let Some(parent) = self.parent.clone()
            && let Some(parent_scope) = self
                .imports
                .iter()
                .find_map(|(p, local)| (*local == scope).then_some(*p))
        {
            let mut parent = parent.lock().expect("comparison index");
            return match parent.dynamic_anchor(parent_scope, fragment, name, attempt)? {
                Some((target, target_scope)) => {
                    Ok(Some((target, self.import(&parent, target_scope, attempt)?)))
                }
                None => Ok(None),
            };
        }
        match self.target(scope, fragment, attempt) {
            Ok((target, scope)) => Ok((target
                .get("$dynamicAnchor")
                .and_then(|v| v.as_str())
                .as_deref()
                == Some(name))
            .then_some((target, scope))),
            Err(failure) if failure.kind() == FailureKind::MissingReference => Ok(None),
            Err(failure) => Err(failure),
        }
    }
}
fn child_position(
    root: JsonRef<'_>,
    obi: bool,
    position: Option<SchemaSelector>,
    node: JsonRef<'_>,
    child: JsonRef<'_>,
    attempt: &mut Attempt<'_>,
) -> Result<Option<SchemaSelector>, Failure> {
    let next = match position {
        Some(SchemaSelector::Direct) if node.kind() == JsonKind::Object => {
            attempt.work(SCHEMA_SELECTORS.len())?;
            let name = backend::member_name(child).and_then(|n| n.as_str());
            SCHEMA_SELECTORS
                .iter()
                .find_map(|(key, selector)| (Some(*key) == name.as_deref()).then_some(*selector))
        }
        Some(SchemaSelector::Map | SchemaSelector::MapOrStringArray)
            if node.kind() == JsonKind::Object =>
        {
            Some(SchemaSelector::Direct)
        }
        Some(SchemaSelector::Array) if node.kind() == JsonKind::Array => {
            Some(SchemaSelector::Direct)
        }
        _ => None,
    };
    if next.is_none() && obi && configured_top(root, child, true) {
        Ok(Some(SchemaSelector::Direct))
    } else {
        Ok(next)
    }
}

// A selected node can share its arena with an OBI without belonging to that
// document subtree. Check ancestry up to the configured root or a contained
// schema root, then follow the same schema edges as a pointer reference.
fn contained_selection(
    root: JsonRef<'_>,
    schema: JsonRef<'_>,
    attempt: &mut Attempt<'_>,
) -> Result<Option<bool>, Failure> {
    if backend::occurrence(root).0 != backend::occurrence(schema).0 || !is_obi(root) {
        return Ok(None);
    }
    let mut node = schema;
    let mut path = Vec::new();
    while !configured_top(root, node, true) {
        attempt.work(1)?;
        if backend::occurrence(root) == backend::occurrence(node) {
            return Ok(Some(false));
        }
        let Some(parent) = backend::parent(node) else {
            return Ok(None);
        };
        attempt.allocate(2 * size_of::<JsonRef<'_>>())?;
        path.push(node);
        node = parent;
    }
    let mut position = Some(SchemaSelector::Direct);
    for child in path.into_iter().rev() {
        position = child_position(root, false, position, node, child, attempt)?;
        node = child;
    }
    Ok(Some(
        position == Some(SchemaSelector::Direct)
            && matches!(schema.kind(), JsonKind::Boolean | JsonKind::Object),
    ))
}

fn fragment_target(
    root: &JsonValue,
    pointer: &str,
    obi: bool,
    attempt: &mut Attempt<'_>,
) -> Result<JsonValue, Failure> {
    attempt.work(pointer.len().saturating_mul(4).saturating_add(1))?;
    let obi = obi && is_obi(root.view());
    let mut position = (!obi).then_some(SchemaSelector::Direct);
    let mut node = root.view();
    let path = pointer.strip_prefix('/').unwrap_or(pointer);
    for segment in path.split('/').filter(|_| !pointer.is_empty()) {
        attempt.work(segment.len().saturating_mul(4).saturating_add(1))?;
        let mut decoded = attempt.vector::<u16>(segment.len())?;
        let mut units = segment.encode_utf16();
        while let Some(unit) = units.next() {
            decoded.push(if unit == b'~' as u16 {
                match units.next() {
                    Some(unit) if unit == b'0' as u16 => b'~' as u16,
                    Some(unit) if unit == b'1' as u16 => b'/' as u16,
                    _ => return Err(Failure::from(FailureKind::InvalidReference)),
                }
            } else {
                unit
            });
        }
        let child = match node.kind() {
            JsonKind::Object => {
                let mut found = None;
                attempt.allocate(decoded.len().saturating_mul(8))?;
                for member in
                    backend::member_candidates_utf16(node, &decoded, |cost| attempt.work(cost))?
                {
                    attempt.work(
                        member
                            .name
                            .encoded_len()
                            .saturating_add(decoded.len())
                            .saturating_add(1),
                    )?;
                    if member
                        .name
                        .as_string()
                        .expect("name")
                        .utf16_units()
                        .eq(decoded.iter().copied())
                    {
                        if found.is_some() {
                            return Err(Failure::from(FailureKind::DuplicateMember));
                        }
                        found = Some(member.value);
                    }
                }
                found.ok_or(FailureKind::MissingReference)?
            }
            JsonKind::Array => {
                // Index syntax is ASCII and must use the canonical array spelling.
                if decoded.is_empty() || (decoded.len() > 1 && decoded[0] == b'0' as u16) {
                    return Err(Failure::from(FailureKind::InvalidReference));
                }
                let mut index = 0usize;
                for unit in decoded {
                    if !(b'0' as u16..=b'9' as u16).contains(&unit) {
                        return Err(Failure::from(FailureKind::InvalidReference));
                    }
                    index = index
                        .checked_mul(10)
                        .and_then(|n| n.checked_add((unit - b'0' as u16) as usize))
                        .ok_or(FailureKind::MissingReference)?;
                }
                let mut elements = node.elements().expect("array");
                if index >= elements.len() {
                    return Err(Failure::from(FailureKind::MissingReference));
                }
                attempt.work(index.saturating_add(1))?;
                elements.nth(index).expect("existing element")
            }
            _ => return Err(Failure::from(FailureKind::MissingReference)),
        };
        // Track schema placement during the pointer walk, reusing the core and
        // evaluator's normative selectors. Map/array containers are not schemas.
        position = child_position(root.view(), obi, position, node, child, attempt)?;
        node = child;
    }
    if position != Some(SchemaSelector::Direct)
        || !matches!(node.kind(), JsonKind::Object | JsonKind::Boolean)
    {
        return Err(FailureKind::MissingReference.into());
    }
    Ok(node.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ComparisonLimits;
    use std::sync::atomic::AtomicBool;
    fn json(text: &str) -> JsonValue {
        JsonValue::parse(text).unwrap()
    }
    #[test]
    fn references_use_each_supplied_root_base_and_external_context() {
        let selected = json(r##"{"$ref":"#/$defs/A"}"##);
        let input = ComparisonContext::new(json(r##"{"$defs":{"A":{"type":"string"}}}"##))
            .with_base("https://example.test/root")
            .with_resource(
                "https://example.test/other/a",
                json(r##"{"$id":"https://example.test/canonical/a","$ref":"b"}"##),
            )
            .with_resource("https://example.test/canonical/b", json("false"))
            .schema(selected.clone());
        let control = AtomicBool::new(false);
        let mut attempt = Attempt::new(ComparisonLimits::default(), &control);
        let resources = Resources::new(&input, crate::ComparisonSide::Left, &mut attempt).unwrap();
        let reference = json(r##""#/$defs/A""##);
        assert_eq!(
            resources
                .resolve(0, reference.view(), &mut attempt)
                .unwrap()
                .0
                .text(),
            r##"{"type":"string"}"##
        );
        let external = json(r##""other/a""##);
        let (a, scope) = resources.resolve(0, external.view(), &mut attempt).unwrap();
        let (b, _) = resources
            .resolve(scope, a.get("$ref").unwrap(), &mut attempt)
            .unwrap();
        assert_eq!(b.text(), "false");
        let other = ComparisonContext::new(json(r##"{"$defs":{"A":true}}"##)).schema(selected);
        assert_eq!(
            Resources::new(&other, crate::ComparisonSide::Left, &mut attempt)
                .unwrap()
                .resolve(0, reference.view(), &mut attempt)
                .unwrap()
                .0
                .text(),
            "true"
        );
    }
    #[test]
    fn pointer_ambiguity_missing_context_and_resource_aliases_are_failures() {
        let control = AtomicBool::new(false);
        let mut attempt = Attempt::new(ComparisonLimits::default(), &control);
        let input = {
            let schema = json(
                r##"{"$defs":{"a/b":{"prefixItems":[true,false]}},"duplicate":true,"duplicate":false}"##,
            );
            ComparisonContext::new(schema.clone()).schema(schema)
        };
        let resources = Resources::new(&input, crate::ComparisonSide::Left, &mut attempt).unwrap();
        let reference = json(r##""#/$defs/a~1b/prefixItems/1""##);
        assert_eq!(
            resources
                .resolve(0, reference.view(), &mut attempt)
                .unwrap()
                .0
                .text(),
            "false"
        );
        for (text, error) in [
            (
                r##""#/duplicate""##,
                Failure::from(FailureKind::DuplicateMember),
            ),
            (
                r##""#/a~2b""##,
                Failure::from(FailureKind::InvalidReference),
            ),
            (
                r##""relative""##,
                Failure::from(FailureKind::InvalidReference),
            ),
            (
                r##""https://missing.test/""##,
                Failure::from(FailureKind::MissingReference),
            ),
        ] {
            assert!(
                matches!(resources.resolve(0,json(text).view(),&mut attempt),Err(found) if found.kind()==error.kind())
            );
        }
        let schema = json("true");
        let duplicate = ComparisonContext::new(schema.clone())
            .with_resource("https://x/a/../b", json("true"))
            .with_resource("https://x/b#", json("false"))
            .schema(schema);
        assert!(matches!(
            Resources::new(&duplicate, crate::ComparisonSide::Left, &mut attempt)
                .map_err(|e| e.kind()),
            Err(FailureKind::InvalidReference)
        ));
    }
}
