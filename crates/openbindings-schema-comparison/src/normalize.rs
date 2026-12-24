use crate::ComparisonFailureKind as FailureKind;
use crate::{
    ComparisonFailure as Failure, SchemaInput,
    budget::Attempt,
    merge,
    reference::Resources,
    value::{self, Name, Object, Value},
};
use openbindings::{JsonKind, JsonRef, JsonValue};
use openbindings_internal_json::backend;
use openbindings_internal_schema::uri;
use std::{collections::BTreeMap, sync::Arc};

pub(crate) fn is(name: &[u16], text: &str) -> bool {
    name.iter().copied().eq(text.encode_utf16())
}
/// All callers use short ASCII profile keyword constants; no allocation or
/// Unicode conversion of arbitrary names occurs during keyword lookup.
pub(crate) fn get<'a, T>(map: &'a BTreeMap<Name, T>, text: &str) -> Option<&'a T> {
    let mut key = [0u16; 32];
    for (unit, byte) in key.iter_mut().zip(text.bytes()) {
        *unit = u16::from(byte);
    }
    map.get(&key[..text.len()])
}
/// The value under a keyword. A lookup that must know a target it has met
/// before uses [`get`], which keeps it shared.
pub(crate) fn get_value<'a>(map: &'a Object, text: &str) -> Option<&'a Value> {
    get(map, text).map(Value::view)
}
pub(crate) fn known(name: &[u16]) -> bool {
    [
        "allOf",
        "$defs",
        "oneOf",
        "anyOf",
        "type",
        "enum",
        "const",
        "properties",
        "required",
        "additionalProperties",
        "items",
        "minimum",
        "maximum",
        "exclusiveMinimum",
        "exclusiveMaximum",
        "minLength",
        "maxLength",
        "minItems",
        "maxItems",
    ]
    .iter()
    .any(|key| is(name, key))
}
pub(crate) fn stripped(name: &[u16]) -> bool {
    name.starts_with(&[b'x' as u16, b'-' as u16])
        || [
            "title",
            "description",
            "examples",
            "default",
            "deprecated",
            "readOnly",
            "writeOnly",
            "$schema",
            "$comment",
            "format",
            "discriminator",
        ]
        .iter()
        .any(|key| is(name, key))
}
pub(crate) fn constraining(key: &[u16]) -> bool {
    !stripped(key)
        && !["$defs", "$id", "$anchor", "$dynamicAnchor", "$vocabulary"]
            .iter()
            .any(|k| is(key, k))
}
pub(crate) fn outside(
    object: &Object,
    depth: usize,
    attempt: &mut Attempt<'_>,
) -> Result<bool, Failure> {
    attempt.depth(depth)?;
    attempt.work(object.len().saturating_mul(512).saturating_add(1))?;
    if object.keys().any(|key| !known(key)) {
        return Ok(true);
    }
    if let Some(Value::Array(branches)) = get(object, "allOf") {
        for branch in branches {
            if let Value::Object(object) = branch.body()
                && outside(object, depth + 1, attempt)?
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

// Retention belongs to this schema's own schema subtree, never its resource.
fn keep_defs(
    schema: JsonRef<'_>,
    _depth: usize,
    attempt: &mut Attempt<'_>,
) -> Result<bool, Failure> {
    attempt.scratch(|attempt| keep_defs_scratch(schema, attempt))
}
fn keep_defs_scratch(schema: JsonRef<'_>, attempt: &mut Attempt<'_>) -> Result<bool, Failure> {
    let mut pending = attempt.vector(1)?;
    pending.push(schema.to_owned());
    while let Some(schema) = pending.pop() {
        attempt.work(1)?;
        let empty = exact_empty(schema.view(), attempt)?;
        if let Some(members) = schema.view().members() {
            for member in members {
                let key = value::name(member.name, attempt)?;
                if !known(&key)
                    && !stripped(&key)
                    && !is(&key, "$ref")
                    && !(empty && is(&key, "not"))
                {
                    return Ok(true);
                }
            }
        }
        let mut failure = None;
        openbindings_internal_schema::schema_index::each_schema_child(schema.view(), |child| {
            if failure.is_none() {
                match attempt.allocate(2 * std::mem::size_of::<openbindings::JsonValue>()) {
                    Ok(()) => pending.push(child.to_owned()),
                    Err(e) => failure = Some(e),
                }
            }
        });
        if let Some(error) = failure {
            return Err(error);
        }
    }
    Ok(false)
}
// Recognize only the exact empty spelling after Boolean mapping and stripping.
// Definitions are scanned separately, so other retained content still keeps them.
fn exact_empty(schema: JsonRef<'_>, attempt: &mut Attempt<'_>) -> Result<bool, Failure> {
    if schema.as_bool() == Some(false) {
        return Ok(true);
    }
    let Some(not) = schema.get("not") else {
        return Ok(false);
    };
    for member in schema.members().ok_or(FailureKind::InvalidSchema)? {
        let key = value::name(member.name, attempt)?;
        if !stripped(&key) && !is(&key, "not") && !is(&key, "$defs") {
            return Ok(false);
        }
    }
    if not.as_bool() == Some(true) {
        return Ok(true);
    }
    let Some(members) = not.members() else {
        return Ok(false);
    };
    for member in members {
        if !stripped(&value::name(member.name, attempt)?) {
            return Ok(false);
        }
    }
    Ok(true)
}
fn retained_applicator(key: &[u16]) -> bool {
    [
        "not",
        "if",
        "then",
        "else",
        "dependentSchemas",
        "prefixItems",
        "contains",
        "patternProperties",
        "propertyNames",
        "unevaluatedItems",
        "unevaluatedProperties",
    ]
    .iter()
    .any(|s| is(key, s))
}
pub(crate) fn normalize(
    input: &SchemaInput,
    side: crate::ComparisonSide,
    directional: bool,
    attempt: &mut Attempt<'_>,
) -> Result<Value, Failure> {
    let resources = Resources::new(input, side, attempt)?;
    let active = attempt.vector(129)?;
    Engine::<false> {
        resources,
        active,
        guarded_prefix: 0,
        marks: Vec::new(),
        expansion: None,
        leaves: None,
        accounted_for: None,
        path: Vec::new(),
        scope: Vec::new(),
        directional,
    }
    .schema(input.schema.view(), 0, 0, attempt)
}
pub(crate) fn normalize_with_references(
    input: &SchemaInput,
    side: crate::ComparisonSide,
    leaves: &BTreeMap<crate::reference_identity::ReferenceKey, ()>,
    accounted_for: &dyn Fn(crate::ReferenceContext<'_>) -> bool,
    attempt: &mut Attempt<'_>,
) -> Result<Value, Failure> {
    let resources = Resources::new(input, side, attempt)?;
    let active = attempt.vector(129)?;
    Engine::<true> {
        resources,
        active,
        guarded_prefix: 0,
        marks: Vec::new(),
        expansion: None,
        leaves: Some(leaves),
        accounted_for: Some(accounted_for),
        path: Vec::new(),
        scope: Vec::new(),
        directional: false,
    }
    .schema(input.schema.view(), 0, 0, attempt)
}
struct Engine<'a, const REFERENCES: bool> {
    path: Name,
    leaves: Option<&'a BTreeMap<crate::reference_identity::ReferenceKey, ()>>,
    accounted_for: Option<&'a dyn Fn(crate::ReferenceContext<'_>) -> bool>,
    resources: Resources,
    active: Vec<Frame>,
    /// Ancestors already on the path at the last structural step.
    guarded_prefix: usize,
    /// Allocated only on the first guarded closure, indexed by active position.
    marks: Vec<Option<usize>>,
    expansion: Option<Expansion>,
    /// The dynamic scope of the schema being normalized: the resources entered
    /// on the path from the compared schema, outermost first, each once, with the active path length upon entry.
    scope: Vec<(usize, usize)>,
    directional: bool,
}
type Frame = ((usize, usize), usize);

// Combine child dependencies by keeping the outermost frame a closure
// reached. A dynamic override or an unresolved cycle always wins.
#[derive(Clone, Copy, Default, Eq, Ord, PartialEq, PartialOrd)]
enum Dependency {
    Path,
    Closure(usize),
    #[default]
    None,
}

#[derive(Default)]
struct Expansion {
    dependency: Dependency,
    followed: Vec<Frame>,
}

impl Expansion {
    fn record(&mut self, frames: &[Frame], attempt: &mut Attempt<'_>) -> Result<(), Failure> {
        attempt.work(frames.len())?;
        let len = self.followed.len().saturating_add(frames.len());
        if len > self.followed.capacity() {
            let capacity = len.max(self.followed.capacity().saturating_mul(2));
            attempt.allocate(capacity.saturating_mul(size_of::<Frame>()))?;
            self.followed.reserve_exact(capacity - self.followed.len());
        }
        self.followed.extend_from_slice(frames);
        Ok(())
    }

    fn finish(&mut self, attempt: &mut Attempt<'_>) -> Result<(), Failure> {
        if self.followed.len() > 1 {
            attempt.work(
                self.followed
                    .len()
                    .saturating_mul(self.followed.len().ilog2() as usize + 1),
            )?;
            self.followed.sort_unstable();
            self.followed.dedup();
        }
        Ok(())
    }
}

pub(crate) struct CachedTarget {
    value: Arc<Value>,
    paths: Option<Arc<RecursivePaths>>,
}

struct RecursivePaths {
    followed: Vec<Frame>,
    // Entering a new resource changes the active suffix in which a reference
    // is allowed to close a cycle.
    scope: Vec<usize>,
}

impl RecursivePaths {
    fn reusable(
        &self,
        active: &[Frame],
        scope: &[(usize, usize)],
        attempt: &mut Attempt<'_>,
    ) -> Result<bool, Failure> {
        attempt.work(scope.len() + active.len() * (self.followed.len().ilog2() as usize + 1))?;
        // A closed form from a different entry path might now hit an
        // ancestor before it reaches its own binder (e.g. enter A via B
        // after caching A -> B -> A). Replay that path normally.
        Ok(self
            .scope
            .iter()
            .copied()
            .eq(scope.iter().map(|entry| entry.0))
            && !active
                .iter()
                .any(|frame| self.followed.binary_search(frame).is_ok()))
    }
}

impl<const REFERENCES: bool> Engine<'_, REFERENCES> {
    /// Record entering `scope`'s resource; true when the caller must leave it.
    fn enter_scope(&mut self, scope: usize, attempt: &mut Attempt<'_>) -> Result<bool, Failure> {
        attempt.work(self.scope.len().saturating_add(1))?;
        if self.scope.iter().any(|&(resource, _)| resource == scope) {
            return Ok(false);
        }
        attempt.allocate(size_of::<(usize, usize)>())?;
        self.scope.push((scope, self.active.len()));
        Ok(true)
    }
    fn child(
        &mut self,
        schema: JsonRef<'_>,
        scope: usize,
        depth: usize,
        position: (&[u16], Option<&Name>),
        retained: bool,
        attempt: &mut Attempt<'_>,
    ) -> Result<Value, Failure> {
        let previous = if REFERENCES {
            let mut path = crate::reference_identity::segment(&self.path, position.0, attempt)?;
            if let Some(name) = position.1 {
                path = crate::reference_identity::segment(&path, name, attempt)?;
            }
            Some(std::mem::replace(&mut self.path, path))
        } else {
            None
        };
        let previous_guard = self.guarded_prefix;
        if ["properties", "additionalProperties", "items"]
            .iter()
            .any(|k| is(position.0, k))
        {
            self.guarded_prefix = self.active.len();
        }
        let result = if retained {
            self.retained_schema(schema, scope, depth, attempt)
        } else {
            self.schema(schema, scope, depth, attempt)
        };
        self.guarded_prefix = previous_guard;
        if let Some(previous) = previous {
            self.path = previous;
        }
        result
    }
    fn schema(
        &mut self,
        schema: JsonRef<'_>,
        scope: usize,
        depth: usize,
        attempt: &mut Attempt<'_>,
    ) -> Result<Value, Failure> {
        attempt.depth(depth)?;
        let scope = self.resources.enter(schema, scope, attempt)?;
        let entered = self.enter_scope(scope, attempt)?;
        self.active.push((backend::occurrence(schema), scope));
        let result = self.inner(schema, scope, depth, attempt);
        self.active.pop();
        let mark = self.marks.get_mut(self.active.len()).and_then(Option::take);
        let result = match (result, mark) {
            (Ok(body), Some(id)) if body.refers_to(id, 0, attempt)? => {
                attempt.allocate(size_of::<Value>())?;
                Ok(Value::Recursive(id, Box::new(body)))
            }
            (result, _) => result,
        };
        if entered {
            self.scope.pop();
        }
        result.map_err(|failure| {
            self.resources
                .locate_failure(failure, schema, scope, attempt)
        })
    }
    fn target_schema(
        &mut self,
        reference: JsonRef<'_>,
        schema: JsonRef<'_>,
        scope: usize,
        depth: usize,
        attempt: &mut Attempt<'_>,
    ) -> Result<Value, Failure> {
        let scope = self.resources.enter(schema, scope, attempt)?;
        let identity = (backend::occurrence(schema), scope);
        // Dynamic scope grows by appending distinct resources. Only frames
        // entered since the newest resource have the current dynamic scope.
        let start = self.scope.last().expect("referring resource").1;
        let active = &self.active[start..];
        attempt.work(active.len().saturating_add(1))?;
        if let Some(offset) = active.iter().rposition(|frame| *frame == identity) {
            let position = start + offset;
            let mut guarded = position < self.guarded_prefix;
            let referring_schema = backend::parent(reference).expect("reference keyword");
            for sibling in referring_schema
                .members()
                .ok_or(FailureKind::InvalidSchema)?
            {
                if backend::occurrence(sibling.value) != backend::occurrence(reference)
                    && constraining(&value::name(sibling.name, attempt)?)
                {
                    guarded = false;
                    break;
                }
            }
            let target = if guarded {
                if self.marks.is_empty() {
                    self.marks = attempt.vector(self.active.capacity())?;
                    self.marks.resize(self.active.capacity(), None);
                }
                self.depend_on(Dependency::Closure(position));
                if let Some(expansion) = &mut self.expansion {
                    expansion.record(&[identity], attempt)?;
                }
                Some(*self.marks[position].get_or_insert_with(|| attempt.new_cycle_mark()))
            } else if self.directional {
                self.depend_on(Dependency::Path);
                None
            } else {
                return Err(self.resources.locate_failure(
                    FailureKind::ReferenceCycle.into(),
                    schema,
                    scope,
                    attempt,
                ));
            };
            return Ok(Value::Cycle {
                target,
                authored: reference.to_owned(),
            });
        }
        if REFERENCES {
            return self.schema(schema, scope, depth, attempt);
        }
        let key = (self.resources.identity(), identity.0, scope, depth);
        attempt.work(attempt.normalized.len().saturating_add(1).ilog2() as usize + 1)?;
        if let Some(entry) = attempt.normalized.get(&key) {
            let value = entry.value.clone();
            let paths = entry.paths.clone();
            match paths {
                None => return Ok(Value::Shared(value)),
                Some(paths) if paths.reusable(&self.active[start..], &self.scope, attempt)? => {
                    self.depend_on(Dependency::Closure(self.active.len()));
                    if let Some(parent) = &mut self.expansion {
                        parent.record(&paths.followed, attempt)?;
                    }
                    return Ok(Value::Shared(value));
                }
                _ => {}
            }
        }

        let parent = self.expansion.replace(Expansion::default());
        let mark = attempt.allocation_mark();
        let blocked = attempt.blocked_merges;
        let result = self.schema(schema, scope, depth, attempt)?;
        let mut expansion =
            std::mem::replace(&mut self.expansion, parent).expect("target expansion");
        if blocked != attempt.blocked_merges {
            expansion.dependency = Dependency::Path;
        }
        self.depend_on(expansion.dependency);
        let paths = match expansion.dependency {
            Dependency::Path => return Ok(result),
            // An acyclic target cannot intercept another entry path: if it
            // were an active ancestor, the path from it to this target and
            // back to it would itself be a cycle.
            Dependency::None => None,
            Dependency::Closure(position) => {
                expansion.record(&[identity], attempt)?;
                expansion.finish(attempt)?;
                if let Some(parent) = &mut self.expansion {
                    parent.record(&expansion.followed, attempt)?;
                }
                if position < self.active.len() {
                    return Ok(result);
                }
                let mut scope = attempt.vector(self.scope.len())?;
                scope.extend(self.scope.iter().map(|entry| entry.0));
                Some(Arc::new(RecursivePaths {
                    followed: expansion.followed,
                    scope,
                }))
            }
        };
        attempt.allocate(2048)?;
        let value = match result {
            Value::Shared(value) => value,
            value => Arc::new(value),
        };
        attempt.normalized.insert(
            key,
            CachedTarget {
                value: value.clone(),
                paths,
            },
        );
        attempt.retain_since(mark);
        Ok(Value::Shared(value))
    }
    fn depend_on(&mut self, dependency: Dependency) {
        if let Some(expansion) = &mut self.expansion {
            expansion.dependency = expansion.dependency.min(dependency);
        }
    }
    fn keep_reference(
        &self,
        schema: JsonRef<'_>,
        scope: usize,
        dynamic: bool,
        attempt: &mut Attempt<'_>,
    ) -> Result<bool, Failure> {
        if !REFERENCES {
            return Ok(false);
        }
        let leaves = self.leaves.expect("reference variant");
        attempt.work(leaves.len().saturating_add(1).ilog2() as usize + 1)?;
        attempt.allocate(self.path.len().saturating_mul(2))?;
        if !leaves.contains_key(&(backend::occurrence(schema), dynamic, self.path.clone())) {
            return Ok(false);
        }
        let reference = schema
            .get(if dynamic { "$dynamicRef" } else { "$ref" })
            .expect("reference leaf");
        let spelling = reference.as_str().ok_or(FailureKind::InvalidReference)?;
        Ok((self.accounted_for.expect("reference variant"))(
            self.resources.context(scope, schema, spelling, attempt)?,
        ))
    }
    fn retained_reference(
        &mut self,
        reference: JsonRef<'_>,
        scope: usize,
        depth: usize,
        dynamic: bool,
        attempt: &mut Attempt<'_>,
    ) -> Result<Value, Failure> {
        let (mut target, mut target_scope) = self.resources.resolve(scope, reference, attempt)?;
        if dynamic {
            (target, target_scope) =
                self.dynamic_target(reference, target, target_scope, attempt)?;
        }
        let target =
            self.target_schema(reference, target.view(), target_scope, depth + 1, attempt)?;
        if matches!(target, Value::Cycle { .. }) {
            return Ok(target);
        }
        let authored = value::import(reference, depth, attempt)?;
        attempt.allocate(2 * std::mem::size_of::<Value>())?;
        Ok(Value::Reference(Box::new(authored), Box::new(target)))
    }
    // JSON Schema Core §8.2.3.2: when the initial target's plain-name fragment
    // was created by `$dynamicAnchor`, the target is that name's declaration in
    // the outermost resource of the dynamic scope declaring it, if any.
    fn dynamic_target(
        &mut self,
        reference: JsonRef<'_>,
        initial: JsonValue,
        initial_scope: usize,
        attempt: &mut Attempt<'_>,
    ) -> Result<(JsonValue, usize), Failure> {
        let text = reference.as_str().ok_or(FailureKind::InvalidReference)?;
        let fragment = text.split_once('#').map_or("", |(_, fragment)| fragment);
        attempt.work(fragment.len().saturating_mul(4).saturating_add(1))?;
        attempt.allocate(fragment.len().saturating_mul(4))?;
        let name = uri::decode_fragment(fragment).ok_or(FailureKind::InvalidReference)?;
        if name.is_empty()
            || name.starts_with('/')
            || initial
                .get("$dynamicAnchor")
                .and_then(|v| v.as_str())
                .as_deref()
                != Some(name.as_str())
        {
            return Ok((initial, initial_scope));
        }
        self.depend_on(Dependency::Path);
        for position in 0..self.scope.len() {
            let scope = self.scope[position].0;
            if let Some(found) = self
                .resources
                .dynamic_anchor(scope, fragment, &name, attempt)?
            {
                return Ok(found);
            }
        }
        Ok((initial, initial_scope))
    }
    fn retained_keyword(
        &mut self,
        key: &[u16],
        raw: JsonRef<'_>,
        scope: usize,
        depth: usize,
        attempt: &mut Attempt<'_>,
    ) -> Result<Value, Failure> {
        if [
            "dependentSchemas",
            "patternProperties",
            "properties",
            "$defs",
        ]
        .iter()
        .any(|s| is(key, s))
        {
            self.child_map(key, raw, scope, depth + 1, true, attempt)
        } else if ["prefixItems", "allOf", "oneOf", "anyOf"]
            .iter()
            .any(|s| is(key, s))
        {
            let elements = raw.elements().ok_or(FailureKind::InvalidSchema)?;
            let mut children = attempt.vector(elements.len())?;
            for child in elements {
                children.push(self.child(child, scope, depth + 1, (key, None), true, attempt)?);
            }
            Ok(if is(key, "oneOf") || is(key, "anyOf") {
                Value::Union(children)
            } else {
                Value::Array(children)
            })
        } else {
            self.child(raw, scope, depth, (key, None), true, attempt)
        }
    }
    fn retained_schema(
        &mut self,
        schema: JsonRef<'_>,
        scope: usize,
        depth: usize,
        attempt: &mut Attempt<'_>,
    ) -> Result<Value, Failure> {
        attempt.depth(depth)?;
        let scope = self.resources.enter(schema, scope, attempt)?;
        let entered = self.enter_scope(scope, attempt)?;
        // A reference always follows a fully normalized target. A retained
        // subschema on the path has different normalization rules.
        let result = self.retained_inner(schema, scope, depth, attempt);
        if entered {
            self.scope.pop();
        }
        result.map_err(|failure| {
            self.resources
                .locate_failure(failure, schema, scope, attempt)
        })
    }
    fn retained_inner(
        &mut self,
        schema: JsonRef<'_>,
        scope: usize,
        depth: usize,
        attempt: &mut Attempt<'_>,
    ) -> Result<Value, Failure> {
        if let Some(foreign) = self.resources.foreign(schema, scope, depth, attempt)? {
            return Ok(foreign);
        }
        if let Some(boolean) = schema.as_bool() {
            return boolean_schema(boolean, attempt);
        }
        let mut object = Object::new();
        for member in schema.members().ok_or(FailureKind::InvalidSchema)? {
            let key = value::name(member.name, attempt)?;
            if stripped(&key) {
                continue;
            }
            let child = if is(&key, "type") {
                strings(member.value, true, attempt)?
            } else if is(&key, "required") {
                strings(member.value, false, attempt)?
            } else if is(&key, "$ref") || is(&key, "$dynamicRef") {
                let dynamic = is(&key, "$dynamicRef");
                if self.keep_reference(schema, scope, dynamic, attempt)? {
                    value::import(member.value, depth + 1, attempt)?
                } else {
                    self.retained_reference(member.value, scope, depth + 1, dynamic, attempt)?
                }
            } else if retained_applicator(&key)
                || [
                    "properties",
                    "$defs",
                    "items",
                    "additionalProperties",
                    "allOf",
                    "oneOf",
                    "anyOf",
                ]
                .iter()
                .any(|s| is(&key, s))
            {
                self.retained_keyword(&key, member.value, scope, depth + 1, attempt)?
            } else {
                value::import(member.value, depth + 1, attempt)?
            };
            value::insert(&mut object, key, child, attempt)?;
        }
        Ok(Value::Object(object))
    }
    fn inner(
        &mut self,
        schema: JsonRef<'_>,
        scope: usize,
        depth: usize,
        attempt: &mut Attempt<'_>,
    ) -> Result<Value, Failure> {
        if let Some(foreign) = self.resources.foreign(schema, scope, depth, attempt)? {
            return Ok(foreign);
        }
        if let Some(boolean) = schema.as_bool() {
            return boolean_schema(boolean, attempt);
        }
        let members = schema.members().ok_or(FailureKind::InvalidSchema)?;
        let mut raw = BTreeMap::new();
        // A schema has only fixed-size keyword probes below. Reserving their
        // aggregate work by member count also covers outside-keyword classification.
        attempt.work(members.len().saturating_mul(1024).saturating_add(1))?;
        for member in members {
            let key = value::name(member.name, attempt)?;
            value::insert(&mut raw, key, member.value.to_owned(), attempt)?;
        }
        let keep =
            get(&raw, "$ref").is_some() && self.keep_reference(schema, scope, false, attempt)?;
        // Beside `unevaluatedProperties` or `unevaluatedItems`, the reference
        // stays in place: those keywords see the annotations its target
        // produces, which a separate allOf branch would not.
        let adjacent = !keep
            && get(&raw, "$ref").is_some()
            && (get(&raw, "unevaluatedProperties").is_some()
                || get(&raw, "unevaluatedItems").is_some());
        let inline = get(&raw, "$ref").filter(|_| !keep && !adjacent);
        let mut target = if let Some(reference) = inline {
            let (target, target_scope) =
                self.resources.resolve(scope, reference.view(), attempt)?;
            Some(self.target_schema(
                reference.view(),
                target.view(),
                target_scope,
                depth + 1,
                attempt,
            )?)
        } else {
            None
        };
        let cycle = matches!(target, Some(Value::Cycle { .. }));
        let mut object = Object::new();
        let mut branches = None;
        for (key, raw) in raw {
            if stripped(&key)
                || (is(&key, "$ref") && !keep && !adjacent && !cycle)
                || (is(&key, "$defs") && !keep_defs(schema, depth, attempt)?)
            {
                continue;
            }
            let raw = raw.view();
            if cycle && is(&key, "$ref") {
                value::insert(
                    &mut object,
                    key,
                    target.take().expect("closing reference"),
                    attempt,
                )?;
                continue;
            }
            if is(&key, "$ref") && adjacent {
                let reference = self.retained_reference(raw, scope, depth + 1, false, attempt)?;
                value::insert(&mut object, key, reference, attempt)?;
                continue;
            }
            if is(&key, "allOf") {
                branches = Some(self.branches(&key, raw, scope, depth + 1, attempt)?);
                continue;
            }
            let normalized = self.normalized_keyword(schema, &key, raw, scope, depth, attempt)?;
            value::insert(&mut object, key, normalized, attempt)?;
        }
        let siblings = match branches {
            Some(branches) => merge::all_of(object, branches, depth, self.directional, attempt)?,
            None => Value::Object(object),
        };
        if let Some(target) = target {
            if matches!(siblings.view(), Value::Object(object) if object.is_empty()) {
                return Ok(target);
            }
            let mut conjunction = attempt.vector(2)?;
            conjunction.extend([target, siblings]);
            merge::all_of(Object::new(), conjunction, depth, self.directional, attempt)
        } else {
            Ok(siblings)
        }
    }

    fn normalized_keyword(
        &mut self,
        schema: JsonRef<'_>,
        key: &[u16],
        raw: JsonRef<'_>,
        scope: usize,
        depth: usize,
        attempt: &mut Attempt<'_>,
    ) -> Result<Value, Failure> {
        if is(key, "type") || is(key, "required") {
            return strings(raw, is(key, "type"), attempt);
        }
        if is(key, "properties") {
            return self.child_map(key, raw, scope, depth + 1, false, attempt);
        }
        if is(key, "items") || is(key, "additionalProperties") {
            return self.child(raw, scope, depth + 1, (key, None), false, attempt);
        }
        if is(key, "$defs") || retained_applicator(key) {
            return self.retained_keyword(key, raw, scope, depth + 1, attempt);
        }
        if is(key, "oneOf") || is(key, "anyOf") {
            return self
                .branches(key, raw, scope, depth + 1, attempt)
                .map(Value::Union);
        }
        if is(key, "$dynamicRef") && !self.keep_reference(schema, scope, true, attempt)? {
            return self.retained_reference(raw, scope, depth + 1, true, attempt);
        }
        literal_keyword(key, raw, depth + 1, attempt)
    }

    fn child_map(
        &mut self,
        key: &[u16],
        raw: JsonRef<'_>,
        scope: usize,
        child_depth: usize,
        retained: bool,
        attempt: &mut Attempt<'_>,
    ) -> Result<Value, Failure> {
        let mut object = Object::new();
        for member in raw.members().ok_or(FailureKind::InvalidSchema)? {
            let name = value::name(member.name, attempt)?;
            let child = self.child(
                member.value,
                scope,
                child_depth,
                (key, Some(&name)),
                retained,
                attempt,
            )?;
            value::insert(&mut object, name, child, attempt)?;
        }
        Ok(Value::Object(object))
    }

    fn branches(
        &mut self,
        key: &[u16],
        raw: JsonRef<'_>,
        scope: usize,
        child_depth: usize,
        attempt: &mut Attempt<'_>,
    ) -> Result<Vec<Value>, Failure> {
        let elements = raw.elements().ok_or(FailureKind::InvalidSchema)?;
        if elements.len() == 0 {
            return Err(Failure::from(FailureKind::InvalidSchema));
        }
        let mut values = attempt.vector(elements.len())?;
        for child in elements {
            values.push(self.child(child, scope, child_depth, (key, None), false, attempt)?);
        }
        Ok(values)
    }
}
fn literal_keyword(
    key: &[u16],
    raw: JsonRef<'_>,
    depth: usize,
    attempt: &mut Attempt<'_>,
) -> Result<Value, Failure> {
    if is(key, "enum") && raw.kind() != JsonKind::Array {
        return Err(Failure::from(FailureKind::InvalidSchema));
    }
    if [
        "minimum",
        "maximum",
        "exclusiveMinimum",
        "exclusiveMaximum",
        "minLength",
        "maxLength",
        "minItems",
        "maxItems",
    ]
    .iter()
    .any(|name| is(key, name))
        && raw.kind() != JsonKind::Number
    {
        return Err(Failure::from(FailureKind::InvalidSchema));
    }
    value::import(raw, depth, attempt)
}
fn strings(raw: JsonRef<'_>, types: bool, attempt: &mut Attempt<'_>) -> Result<Value, Failure> {
    let mut names = BTreeMap::new();
    let mut add = |raw: JsonRef<'_>| -> Result<(), Failure> {
        let key = value::name(raw, attempt)?;
        if types
            && ![
                "null", "boolean", "object", "array", "number", "integer", "string",
            ]
            .iter()
            .any(|name| is(&key, name))
        {
            return Err(Failure::from(FailureKind::InvalidSchema));
        }
        // Deduplication is specifically part of type/required normalization.
        attempt.work(
            key.len()
                .saturating_add(1)
                .saturating_mul(12)
                .saturating_mul(names.len().saturating_add(1).ilog2() as usize + 1),
        )?;
        if !names.contains_key(&key) {
            value::insert(&mut names, key, (), attempt)?;
        }
        Ok(())
    };
    if types && raw.kind() == JsonKind::String {
        add(raw)?;
    } else {
        let elements = raw.elements().ok_or(FailureKind::InvalidSchema)?;
        if types && elements.len() == 0 {
            return Err(Failure::from(FailureKind::InvalidSchema));
        }
        for item in elements {
            add(item)?;
        }
    }
    let mut result = attempt.vector(names.len())?;
    for (name, ()) in names {
        result.push(Value::String(name));
    }
    Ok(Value::Array(result))
}

pub(crate) fn boolean_schema(boolean: bool, attempt: &mut Attempt<'_>) -> Result<Value, Failure> {
    let mut object = Object::new();
    if !boolean {
        let key = value::literal("not", attempt)?;
        value::insert(&mut object, key, Value::Object(Object::new()), attempt)?;
    }
    Ok(Value::Object(object))
}

// Definitions are identity context. These equivalences apply directionally,
// including recursively at effective members, without rewriting identity.
pub(crate) fn top(value: &Value, depth: usize, attempt: &mut Attempt<'_>) -> Result<bool, Failure> {
    attempt.depth(depth)?;
    let Value::Object(map) = value.body() else {
        return Ok(false);
    };
    for (key, value) in map {
        if !top_keyword(key, value, depth, attempt)? {
            return Ok(false);
        }
    }
    Ok(true)
}
pub(crate) fn top_keyword(
    key: &[u16],
    value: &Value,
    depth: usize,
    attempt: &mut Attempt<'_>,
) -> Result<bool, Failure> {
    attempt.work(512)?;
    if is(key, "$defs") {
        return Ok(true);
    }
    if is(key, "type") {
        let Value::Array(types) = value else {
            return Ok(false);
        };
        return Ok(["array", "boolean", "null", "number", "object", "string"]
            .iter()
            .all(|name| {
                types
                    .iter()
                    .any(|v| matches!(v,Value::String(s) if is(s,name)))
            }));
    }
    if is(key, "properties") {
        return Ok(matches!(value,Value::Object(m) if m.is_empty()));
    }
    if is(key, "required") {
        return Ok(matches!(value,Value::Array(v) if v.is_empty()));
    }
    if is(key, "items") || is(key, "additionalProperties") {
        // Both can name one target, so what it admits is decided once.
        let Value::Shared(target) = value else {
            return top(value, depth + 1, attempt);
        };
        if let Some(known) = attempt.known_top(target, depth + 1)? {
            return Ok(known);
        }
        let (height, answer) =
            attempt.within(depth + 1, |attempt| top(value, depth + 1, attempt))?;
        attempt.keep_top(target, height, answer);
        return Ok(answer);
    }
    Ok(false)
}
pub(crate) fn empty_member(value: &Value) -> bool {
    matches!(value.body(), Value::Object(m) if m.keys().all(|k| is(k,"not") || is(k,"$defs")) && matches!(get_value(m,"not"),Some(Value::Object(n)) if n.is_empty()))
}
