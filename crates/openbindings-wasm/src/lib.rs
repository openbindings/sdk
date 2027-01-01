#![doc = include_str!("../README.md")]
// A method that returns `Self` is a builder step; dropping its result loses the change.
#![warn(clippy::return_self_not_must_use)]
#![forbid(unsafe_code)]
use openbindings::*;
#[cfg(feature = "json-schema-evaluator")]
use openbindings_json_schema_evaluator::{DefaultEvaluator, DefaultValidator, Limits};
use serde_json::json;
use std::borrow::Cow;
use std::cell::Cell;
use wasm_bindgen::prelude::*;

/// Seed the engine's shared randomized tables while host entropy is available.
/// The supported facade verifies host capability before entering this function.
#[wasm_bindgen(js_name=initializeRuntime)]
pub fn initialize_runtime() {
    let _ = ahash::RandomState::new();
}
fn encoded(value: impl serde::Serialize) -> String {
    serde_json::to_string(&value).expect("SDK metadata is serializable")
}
// JSON text for named fields. Exact pointer fields use the private adapter
// explicitly; ordinary SDK serialization always produces scalar strings.
macro_rules! object {
    ($($key:literal: $value:expr),* $(,)?) => {{
        let mut text = String::from("{");
        $(
            if text.len() > 1 {
                text.push(',');
            }
            text.push_str(&encoded($key));
            text.push(':');
            text.push_str(&encoded(&$value));
        )*
        text.push('}');
        text
    }};
}
mod budget;
mod discovery_step;
mod evaluator_context;
mod exact;
mod limits;
mod native_references;
mod worker;

// A schema location as exact JSON text, so its pointer keeps unpaired units.
fn schema_location(text: &str) -> Result<SchemaOrigin, JsValue> {
    let invalid = || {
        error(
            "invalid-schema-location",
            "expected a retrieval URI or null and an RFC 6901 pointer",
        )
    };
    let value = JsonValue::parse(text).map_err(|_| invalid())?;
    let retrieval = match value.get("retrieval_uri") {
        Some(uri) if uri.kind() == JsonKind::Null => None,
        Some(uri) => Some(uri.as_str().ok_or_else(invalid)?.into_owned()),
        None => return Err(invalid()),
    };
    let pointer = value
        .get("pointer")
        .and_then(exact_json_value::backend::string_pointer)
        .ok_or_else(invalid)?;
    Ok(SchemaOrigin::new(retrieval, pointer))
}
fn error(code: &str, message: impl ToString) -> JsValue {
    JsValue::from_str(&encoded(json!({"code":code,"message":message.to_string()})))
}
fn input_error(e: InputError) -> JsValue {
    let kind = match e.kind() {
        InputErrorKind::InvalidUtf8 => "invalid-utf8",
        InputErrorKind::ByteOrderMark => "byte-order-mark",
        InputErrorKind::Syntax => "syntax",
        InputErrorKind::Limit => "limit",
        _ => "unknown",
    };
    JsValue::from_str(&encoded(
        json!({"code":e.code(),"kind":kind,"byte_offset":e.byte_offset(),"line":e.line(),"byte_column":e.byte_column(),"message":e.to_string()}),
    ))
}
// Admission limits as the facade passes them: bytes, nodes and nesting, each a
// checked 32-bit integer; the facade fills omitted entries from `jsonLimits`.
fn admission(limits: &[u32]) -> Result<JsonLimits, JsValue> {
    let invalid = || error("invalid-json-limits", "expected bytes, nodes and depth");
    let &[max_bytes, max_nodes, max_depth] = limits else {
        return Err(invalid());
    };
    let size = |value: u32| usize::try_from(value).map_err(|_| invalid());
    let mut limits = JsonLimits::default();
    limits.max_bytes = size(max_bytes)?;
    limits.max_nodes = size(max_nodes)?;
    limits.max_depth = size(max_depth)?;
    Ok(limits)
}
fn admission_or_default(limits: Option<Vec<u32>>) -> Result<JsonLimits, JsValue> {
    limits.map_or(Ok(JsonLimits::default()), |limits| admission(&limits))
}
// A document's admission limits for the facade, which bounds ordinary encoding
// for its edits by them.
fn limit_values(limits: JsonLimits) -> Vec<u32> {
    [limits.max_bytes, limits.max_nodes, limits.max_depth]
        .map(|value| u32::try_from(value).unwrap_or(u32::MAX))
        .to_vec()
}
// Absent limits mean the defaults, so ordinary preparation parses nothing.
#[cfg(feature = "json-schema-evaluator")]
fn evaluator(limits: Option<String>) -> Result<DefaultEvaluator, JsValue> {
    let limits: Limits = match limits {
        Some(text) => serde_json::from_str(&text).map_err(|_| {
            error(
                "invalid-evaluator-limits",
                "expected valid evaluator limit settings",
            )
        })?,
        None => Limits::default(),
    };
    Ok(DefaultEvaluator::with_limits(limits))
}
fn control(cancelled: bool) -> std::sync::atomic::AtomicBool {
    std::sync::atomic::AtomicBool::new(cancelled)
}
#[wasm_bindgen]
pub struct WasmJson {
    value: JsonValue,
}
impl std::fmt::Debug for WasmJson {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmJson").finish_non_exhaustive()
    }
}

#[wasm_bindgen]
impl WasmJson {
    #[wasm_bindgen(js_name = valuePrecheck)]
    pub fn value_precheck(&self, cancelled: bool) -> Option<String> {
        value_precheck(&self.value, &control(cancelled))
            .map(|outcome| encoded(exact::json(&outcome)))
    }

    #[wasm_bindgen(js_name= fitsInvocationDepth)]
    pub fn fits_invocation_depth(&self) -> bool {
        exact_json_value::backend::depth_at_most(&self.value, JsonLimits::default().max_depth)
    }

    /// The bindings copy the bytes into module memory once; the value then
    /// keeps that copy as its source.
    #[wasm_bindgen(js_name=parseBytes)]
    pub fn parse_bytes(bytes: Vec<u8>, limits: Option<Vec<u32>>) -> Result<WasmJson, JsValue> {
        JsonValue::parse_owned_with_limits(bytes, admission_or_default(limits)?)
            .map(|value| Self { value })
            .map_err(input_error)
    }
    /// As [`Self::parse_bytes`], for text: the bindings encode it into module
    /// memory directly, so the facade never holds a copy of its UTF-8.
    #[wasm_bindgen(js_name=parseText)]
    pub fn parse_text(text: String, limits: Option<Vec<u32>>) -> Result<WasmJson, JsValue> {
        Self::parse_bytes(text.into_bytes(), limits)
    }
    #[must_use]
    pub fn retain(&self) -> WasmJson {
        Self {
            value: self.value.clone(),
        }
    }
    pub fn text(&self) -> String {
        self.value.text().into()
    }
    pub fn bytes(&self) -> Vec<u8> {
        self.value.bytes().into()
    }
    pub fn at(&self, pointer: &str) -> Option<WasmJson> {
        self.value.at(pointer).map(|v| Self {
            value: v.to_owned(),
        })
    }
    /// Resolve a pointer, given as an exact JSON string, as `locate` reads it;
    /// a malformed pointer selects nothing, as it does for `at`.
    #[wasm_bindgen(js_name=atPointer)]
    pub fn at_pointer(&self, pointer: &str) -> Option<WasmJson> {
        let pointer = JsonValue::parse(pointer)
            .ok()
            .and_then(|text| exact_json_value::backend::string_pointer(text.view()))?;
        self.value.at_pointer(&pointer).map(|v| Self {
            value: v.to_owned(),
        })
    }
    /// Locate a pointer, given as an exact JSON string, relative to this value.
    pub fn locate(&self, pointer: &str) -> Result<String, JsValue> {
        let pointer = JsonValue::parse(pointer)
            .ok()
            .and_then(|text| exact_json_value::backend::string_pointer(text.view()))
            .ok_or_else(|| error("invalid-pointer", "expected an RFC 6901 pointer"))?;
        Ok(encoded(exact::json(&self.value.locate(&pointer))))
    }
    pub fn get(&self, name: &str) -> Option<WasmJson> {
        self.value.get(name).map(|v| Self {
            value: v.to_owned(),
        })
    }
    pub fn metadata(&self) -> String {
        object!(
            "duplicate_names": self.value.has_duplicate_names(),
            "kind": format!("{:?}", self.value.kind()).to_lowercase(),
            "location": exact::json(&self.value.location()),
        )
    }
    pub fn members(&self) -> Option<WasmMembers> {
        (self.value.kind() == JsonKind::Object).then(|| WasmMembers {
            source: self.value.clone(),
            index: 0,
        })
    }
    pub fn elements(&self) -> Option<WasmElements> {
        (self.value.kind() == JsonKind::Array).then(|| WasmElements {
            source: self.value.clone(),
            index: 0,
        })
    }
    pub fn equals(&self, other: &WasmJson) -> Option<bool> {
        self.value.semantic_eq(&other.value)
    }
    pub fn document(&self) -> WasmDocument {
        WasmDocument {
            handle: DocumentHandle::new(Document::from_json(self.value.clone())),
        }
    }
}
/// A retained source plus position, not a self-referential borrowed iterator.
#[wasm_bindgen]
pub struct WasmMembers {
    source: JsonValue,
    index: usize,
}
impl std::fmt::Debug for WasmMembers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmMembers").finish_non_exhaustive()
    }
}

#[wasm_bindgen]
impl WasmMembers {
    #[wasm_bindgen(js_name = next)]
    pub fn advance(&mut self) -> Option<WasmMember> {
        let member = exact_json_value::backend::member_at(self.source.view(), self.index)?;
        let result = WasmMember {
            index: self.index,
            name: member.name.to_owned(),
            value: member.value.to_owned(),
        };
        self.index += 1;
        Some(result)
    }
}
#[wasm_bindgen]
pub struct WasmElements {
    source: JsonValue,
    index: usize,
}
impl std::fmt::Debug for WasmElements {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmElements").finish_non_exhaustive()
    }
}

#[wasm_bindgen]
impl WasmElements {
    #[wasm_bindgen(js_name = next)]
    pub fn advance(&mut self) -> Option<WasmJson> {
        let value = self.source.view().element(self.index)?.to_owned();
        self.index += 1;
        Some(WasmJson { value })
    }
}
#[wasm_bindgen]
pub struct WasmMember {
    index: usize,
    name: JsonValue,
    value: JsonValue,
}
impl std::fmt::Debug for WasmMember {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmMember").finish_non_exhaustive()
    }
}

#[wasm_bindgen]
impl WasmMember {
    pub fn index(&self) -> usize {
        self.index
    }
    pub fn name(&self) -> WasmJson {
        WasmJson {
            value: self.name.clone(),
        }
    }
    pub fn value(&self) -> WasmJson {
        WasmJson {
            value: self.value.clone(),
        }
    }
    #[must_use]
    pub fn retain(&self) -> WasmMember {
        Self {
            index: self.index,
            name: self.name.clone(),
            value: self.value.clone(),
        }
    }
}
// wasm-bindgen permits receiver substitution between these transparent wrappers.
// Keep their layout identical, but make authority and mutability Rust enum states.
// A proven revision contains no editable Document, even under receiver substitution.
enum DocumentRevision {
    Editable(Document),
    ConformantDocument(ConformantDocument),
}
struct DocumentHandle {
    revision: DocumentRevision,
    assessment: Option<Box<Result<DocumentValidation, VersionRefusal>>>,
    taken: Cell<bool>,
}
impl DocumentHandle {
    fn new(document: Document) -> Self {
        Self {
            revision: DocumentRevision::Editable(document),
            assessment: None,
            taken: Cell::new(false),
        }
    }
    fn document(&self) -> &Document {
        match &self.revision {
            DocumentRevision::Editable(document) => document,
            DocumentRevision::ConformantDocument(proof) => proof.document(),
        }
    }
    fn editable_document(&mut self) -> Option<&mut Document> {
        match &mut self.revision {
            DocumentRevision::Editable(document) => Some(document),
            DocumentRevision::ConformantDocument(_) => None,
        }
    }
    fn editable(&mut self) -> Result<&mut Document, JsValue> {
        self.editable_document().ok_or_else(|| {
            error(
                "immutable-document",
                "A conformant revision cannot be edited.",
            )
        })
    }
    // The facade edits a newly retained handle. Replace its immutable snapshot
    // only after the complete batch succeeds; proof handles cannot be edited.
    fn edit(
        &mut self,
        apply: impl FnOnce(&Document) -> Result<Document, EditError>,
    ) -> Result<(), JsValue> {
        let next = apply(self.editable()?).map_err(edit_error)?;
        self.revision = DocumentRevision::Editable(next);
        self.assessment = None;
        Ok(())
    }
    fn into_document(self) -> Document {
        match self.revision {
            DocumentRevision::Editable(document) => document,
            DocumentRevision::ConformantDocument(proof) => proof.into_inner(),
        }
    }
    fn with_assessment<T>(
        &self,
        read: impl FnOnce(&Result<DocumentValidation, VersionRefusal>) -> T,
    ) -> T {
        match &self.assessment {
            Some(assessment) => read(assessment),
            None => read(&self.document().validate()),
        }
    }
    fn proof(&self, code: &str) -> Result<ConformantDocument, JsValue> {
        match &self.revision {
            DocumentRevision::ConformantDocument(proof) => Ok(proof.clone()),
            DocumentRevision::Editable(document) => document
                .validate()
                .ok()
                .and_then(|v| v.conformant())
                .ok_or_else(|| error(code, "A conformant document is required.")),
        }
    }
}
#[wasm_bindgen]
#[repr(transparent)]
pub struct WasmDocument {
    handle: DocumentHandle,
}
impl std::fmt::Debug for WasmDocument {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmDocument").finish_non_exhaustive()
    }
}

#[wasm_bindgen]
impl WasmDocument {
    /// The bindings copy the bytes into module memory once; the document then
    /// keeps that copy as its text.
    #[wasm_bindgen(js_name=parseBytes)]
    pub fn parse_bytes(bytes: Vec<u8>, limits: Option<Vec<u32>>) -> Result<WasmDocument, JsValue> {
        Document::parse_owned_with_limits(bytes, admission_or_default(limits)?)
            .map(|document| Self {
                handle: DocumentHandle::new(document),
            })
            .map_err(input_error)
    }
    /// As [`Self::parse_bytes`], for text encoded into module memory directly.
    #[wasm_bindgen(js_name=parseText)]
    pub fn parse_text(text: String, limits: Option<Vec<u32>>) -> Result<WasmDocument, JsValue> {
        Self::parse_bytes(text.into_bytes(), limits)
    }
    /// The admission limits this revision keeps: bytes, nodes and nesting.
    pub fn limits(&self) -> Vec<u32> {
        limit_values(self.handle.document().limits())
    }
    /// Estimated heap bytes retained by this document snapshot's shared storage.
    #[wasm_bindgen(js_name=retainedBytes)]
    pub fn retained_bytes(&self) -> usize {
        self.handle.document().retained_bytes()
    }
    /// Create an editable empty OBI.
    pub fn create() -> WasmDocument {
        Self {
            handle: DocumentHandle::new(Document::new()),
        }
    }
    /// One bridge call for ordinary fragments interleaved with exact values.
    /// The facade temporarily transfers each distinct exact owner once. Every
    /// outcome returns those owners, including refusals, before exposing errors.
    /// A batch comes with `envelope`, the UTF-8 bytes and nodes of its own
    /// structure (its array, rows, operations and pointers) beside the values,
    /// so the document's limits apply to what the edit writes, as in Rust.
    #[wasm_bindgen(js_name=editEncoded)]
    pub fn edit_encoded(
        &mut self,
        chunks: Vec<String>,
        indices: Vec<u32>,
        values: Vec<WasmJson>,
        envelope: Vec<u32>,
    ) -> Vec<JsValue> {
        let result = (|| {
            let limits = self.handle.editable()?.limits();
            if chunks.len() != indices.len() + 1 {
                return Err(error("invalid-edit", "invalid exact fragment layout"));
            }
            let &[bytes, nodes] = envelope.as_slice() else {
                return Err(error("invalid-edit", "invalid batch envelope"));
            };
            let envelope = Envelope {
                bytes: bytes as usize,
                nodes: nodes as usize,
            };
            // What the edit writes must fit the document's byte limit; the
            // batch's own structure is beside it.
            let limit = limits.max_bytes.saturating_add(envelope.bytes);
            let mut size = 0usize;
            for length in chunks
                .iter()
                .map(String::len)
                .chain(indices.iter().map(|index| {
                    values
                        .get(*index as usize)
                        .map_or(usize::MAX, |value| value.value.encoded_len())
                }))
            {
                size = size
                    .checked_add(length)
                    .filter(|size| *size <= limit)
                    .ok_or_else(|| {
                        edit_error(EditError::Input(exact_json_value::backend::input_error(
                            InputErrorKind::Limit,
                            "byte-limit",
                            limits.max_bytes,
                        )))
                    })?;
            }
            // Preflight complete UTF-8 extent before allocating the joined input.
            let mut text = String::with_capacity(size);
            for (chunk, index) in chunks.iter().zip(&indices) {
                text.push_str(chunk);
                text.push_str(&values[*index as usize].value.text());
            }
            text.push_str(chunks.last().expect("fragment layout was checked"));
            self.edit_batch(&text, envelope)
        })();
        let mut output = Vec::with_capacity(values.len() + 1);
        output.push(result.err().unwrap_or(JsValue::NULL));
        for value in values {
            output.push(JsValue::from(value));
        }
        output
    }
    pub fn set(&mut self, pointer: &str, value: &WasmJson) -> Result<(), JsValue> {
        self.handle
            .edit(|document| document.set(pointer, &value.value))
    }
    pub fn remove(&mut self, pointer: &str) -> Result<(), JsValue> {
        self.handle.edit(|document| document.remove(pointer))
    }
    #[must_use]
    pub fn retain(&self) -> WasmDocument {
        Self {
            handle: DocumentHandle::new(self.handle.document().clone()),
        }
    }
    pub fn value(&self) -> WasmJson {
        WasmJson {
            value: self.handle.document().value().clone(),
        }
    }
    #[wasm_bindgen(js_name=toBytes)]
    pub fn to_bytes(&self) -> Vec<u8> {
        self.handle.document().as_bytes().into()
    }
    pub fn validate(&self) -> WasmDocumentValidation {
        // A local proof owns paths back to this revision and cannot live in
        // its cache. Keep one assessment for both report and proof transfer.
        let limits = ValidationLimits::default();
        self.validate_with_limits(limits.max_findings, limits.max_pointer_bytes)
    }
    #[wasm_bindgen(js_name=validateWithLimits)]
    pub fn validate_with_limits(
        &self,
        max_findings: usize,
        max_pointer_bytes: usize,
    ) -> WasmDocumentValidation {
        let mut handle = DocumentHandle::new(self.handle.document().clone());
        let mut limits = ValidationLimits::default();
        limits.max_findings = max_findings;
        limits.max_pointer_bytes = max_pointer_bytes;
        handle.assessment = Some(Box::new(handle.document().validate_with_limits(limits)));
        WasmDocumentValidation { handle }
    }
    pub fn references(
        &self,
        resources: &WasmResources,
        cancelled: bool,
        max_report_bytes: usize,
    ) -> String {
        let mut limits = ReferenceLimits::default();
        limits.max_report_bytes = max_report_bytes;
        encoded(exact::json(
            &self.handle.document().references_with_resources_and_limits(
                resources.resources.clone(),
                limits,
                &control(cancelled),
            ),
        ))
    }
}
/// Evidence and single-use proof transfer tied to the same Rust snapshot.
#[wasm_bindgen]
#[repr(transparent)]
pub struct WasmDocumentValidation {
    handle: DocumentHandle,
}
impl std::fmt::Debug for WasmDocumentValidation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmDocumentValidation")
            .finish_non_exhaustive()
    }
}

#[wasm_bindgen]
impl WasmDocumentValidation {
    pub fn report(&self) -> String {
        self.handle.with_assessment(validation_report)
    }
    #[wasm_bindgen(js_name=takeConformant)]
    pub fn take_conformant(&self) -> Option<WasmConformantDocument> {
        if self.handle.taken.replace(true) {
            return None;
        }
        self.handle.with_assessment(|assessment| {
            assessment
                .as_ref()
                .ok()?
                .conformant()
                .map(WasmConformantDocument::from_proof)
        })
    }
}
/// Immutable revision owning its established conformance proof.
#[wasm_bindgen]
#[repr(transparent)]
pub struct WasmConformantDocument {
    handle: DocumentHandle,
}
impl std::fmt::Debug for WasmConformantDocument {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmConformantDocument")
            .finish_non_exhaustive()
    }
}

impl WasmConformantDocument {
    fn from_proof(document: ConformantDocument) -> Self {
        Self {
            handle: DocumentHandle {
                revision: DocumentRevision::ConformantDocument(document),
                assessment: None,
                taken: Cell::new(false),
            },
        }
    }
}
#[wasm_bindgen]
impl WasmConformantDocument {
    pub fn retain(&self) -> Result<WasmConformantDocument, JsValue> {
        self.handle
            .proof("document-conformance")
            .map(Self::from_proof)
    }
    #[wasm_bindgen(js_name=intoInner)]
    pub fn into_inner(self) -> WasmDocument {
        WasmDocument {
            handle: DocumentHandle::new(self.handle.into_document()),
        }
    }
    #[wasm_bindgen(js_name=asDocument)]
    pub fn document(&self) -> WasmDocument {
        WasmDocument {
            handle: DocumentHandle::new(self.handle.document().clone()),
        }
    }
    pub fn value(&self) -> WasmJson {
        self.document().value()
    }
    #[wasm_bindgen(js_name=toBytes)]
    pub fn to_bytes(&self) -> Vec<u8> {
        self.document().to_bytes()
    }
    /// The admission limits this revision keeps: bytes, nodes and nesting.
    pub fn limits(&self) -> Vec<u32> {
        limit_values(self.handle.document().limits())
    }
    pub fn validate(&self) -> WasmDocumentValidation {
        self.document().validate()
    }
    /// Locate a schema location, given as exact JSON text, in this document.
    pub fn locate(&self, location: &str) -> Result<String, JsValue> {
        let proof = self.handle.proof("document-conformance")?;
        Ok(encoded(exact::json(
            &proof.locate(&schema_location(location)?),
        )))
    }
    pub fn openbindings(&self) -> Result<String, JsValue> {
        Ok(encoded(
            self.handle.proof("document-conformance")?.openbindings(),
        ))
    }
    pub fn name(&self) -> Result<String, JsValue> {
        Ok(encoded(self.handle.proof("document-conformance")?.name()))
    }
    pub fn version(&self) -> Result<String, JsValue> {
        Ok(encoded(
            self.handle.proof("document-conformance")?.version(),
        ))
    }
    pub fn description(&self) -> Result<String, JsValue> {
        Ok(encoded(
            self.handle.proof("document-conformance")?.description(),
        ))
    }
    #[wasm_bindgen(js_name=schemaNames)]
    pub fn schema_names(&self) -> Result<String, JsValue> {
        Ok(encoded(
            self.handle
                .proof("document-conformance")?
                .schemas()
                .map(|schemas| schemas.into_iter().map(|(key, _)| key).collect::<Vec<_>>()),
        ))
    }
    pub fn schema(&self, key: &str) -> Result<Option<WasmSchema>, JsValue> {
        Ok(self
            .handle
            .proof("document-conformance")?
            .schema(key)
            .map(|schema| WasmSchema { schema }))
    }
    pub fn operations(&self) -> Result<String, JsValue> {
        let entries = self.handle.proof("document-conformance")?.operations();
        Ok(encoded(
            entries.iter().map(operation_metadata).collect::<Vec<_>>(),
        ))
    }
    pub fn operation(&self, key: &str, js_key: &JsValue) -> Result<JsValue, JsValue> {
        let entry = self.handle.proof("document-conformance")?.operation(key);
        Ok(entry
            .as_ref()
            .map_or(JsValue::UNDEFINED, |view| operation_direct(view, js_key)))
    }
    #[wasm_bindgen(js_name=operationValue)]
    pub fn operation_value(&self, key: &str) -> Result<Option<WasmJson>, JsValue> {
        Ok(self
            .handle
            .proof("document-conformance")?
            .operation(key)
            .map(|entry| WasmJson {
                value: entry.value().to_owned(),
            }))
    }
    pub fn bindings(&self) -> Result<String, JsValue> {
        let entries = self.handle.proof("document-conformance")?.bindings();
        Ok(encoded(entries.as_ref().map(|entries| {
            entries.iter().map(binding_metadata).collect::<Vec<_>>()
        })))
    }
    pub fn binding(&self, key: &str) -> Result<String, JsValue> {
        let entry = self.handle.proof("document-conformance")?.binding(key);
        Ok(encoded(entry.as_ref().map(binding_metadata)))
    }
    #[wasm_bindgen(js_name=bindingValue)]
    pub fn binding_value(&self, key: &str) -> Result<Option<WasmJson>, JsValue> {
        Ok(self
            .handle
            .proof("document-conformance")?
            .binding(key)
            .map(|entry| WasmJson {
                value: entry.value().to_owned(),
            }))
    }
    pub fn sources(&self) -> Result<String, JsValue> {
        let entries = self.handle.proof("document-conformance")?.sources();
        Ok(encoded(entries.as_ref().map(|entries| {
            entries.iter().map(source_metadata).collect::<Vec<_>>()
        })))
    }
    pub fn source(&self, key: &str) -> Result<String, JsValue> {
        let entry = self.handle.proof("document-conformance")?.source(key);
        Ok(encoded(entry.as_ref().map(source_metadata)))
    }
    #[wasm_bindgen(js_name=sourceValue)]
    pub fn source_value(&self, key: &str) -> Result<Option<WasmJson>, JsValue> {
        Ok(self
            .handle
            .proof("document-conformance")?
            .source(key)
            .map(|entry| WasmJson {
                value: entry.value().to_owned(),
            }))
    }
    pub fn dependencies(&self) -> Result<String, JsValue> {
        let entries = self.handle.proof("document-conformance")?.dependencies();
        Ok(encoded(entries.as_ref().map(|entries| {
            entries.iter().map(dependency_metadata).collect::<Vec<_>>()
        })))
    }
    pub fn dependency(&self, key: &str) -> Result<String, JsValue> {
        let entry = self.handle.proof("document-conformance")?.dependency(key);
        Ok(encoded(entry.as_ref().map(dependency_metadata)))
    }
    #[wasm_bindgen(js_name=dependencyValue)]
    pub fn dependency_value(&self, key: &str) -> Result<Option<WasmJson>, JsValue> {
        Ok(self
            .handle
            .proof("document-conformance")?
            .dependency(key)
            .map(|entry| WasmJson {
                value: entry.value().to_owned(),
            }))
    }
    #[wasm_bindgen(js_name=operationIdentifiedBy)]
    pub fn operation_identified_by(&self, name: &str) -> Result<String, JsValue> {
        let entry = self
            .handle
            .proof("document-conformance")?
            .operation_identified_by(name);
        Ok(encoded(entry.as_ref().map(operation_metadata)))
    }
    #[wasm_bindgen(js_name=operationBindings)]
    pub fn operation_bindings(&self, key: &str) -> Result<String, JsValue> {
        let entries = self
            .handle
            .proof("document-conformance")?
            .operation(key)
            .map(|entry| entry.bindings());
        Ok(encoded(entries.as_ref().map(|entries| {
            entries.iter().map(binding_metadata).collect::<Vec<_>>()
        })))
    }
    pub fn examples(&self, operation_key: &str) -> Result<String, JsValue> {
        let entries = self
            .handle
            .proof("document-conformance")?
            .operation(operation_key)
            .and_then(|entry| entry.examples());
        Ok(encoded(entries.as_ref().map(|entries| {
            entries.iter().map(example_metadata).collect::<Vec<_>>()
        })))
    }
    pub fn example(&self, operation_key: &str, key: &str) -> Result<String, JsValue> {
        let entry = self
            .handle
            .proof("document-conformance")?
            .operation(operation_key)
            .and_then(|entry| entry.example(key));
        Ok(encoded(entry.as_ref().map(example_metadata)))
    }
    #[wasm_bindgen(js_name=exampleValue)]
    pub fn example_value(
        &self,
        operation_key: &str,
        key: &str,
    ) -> Result<Option<WasmJson>, JsValue> {
        Ok(self
            .handle
            .proof("document-conformance")?
            .operation(operation_key)
            .and_then(|entry| entry.example(key))
            .map(|entry| WasmJson {
                value: entry.value().to_owned(),
            }))
    }
    #[wasm_bindgen(js_name=inputSchema)]
    pub fn input_schema(&self, key: &str) -> Result<Option<WasmSchema>, JsValue> {
        Ok(self
            .handle
            .proof("document-conformance")?
            .operation(key)
            .and_then(|entry| entry.input())
            .map(|schema| WasmSchema { schema }))
    }
    #[wasm_bindgen(js_name=exampleInput)]
    pub fn example_input(
        &self,
        operation_key: &str,
        key: &str,
    ) -> Result<Option<WasmJson>, JsValue> {
        Ok(self
            .handle
            .proof("document-conformance")?
            .operation(operation_key)
            .and_then(|entry| entry.example(key))
            .and_then(|entry| entry.input())
            .map(|value| WasmJson { value }))
    }
    #[wasm_bindgen(js_name=outputSchema)]
    pub fn output_schema(&self, key: &str) -> Result<Option<WasmSchema>, JsValue> {
        Ok(self
            .handle
            .proof("document-conformance")?
            .operation(key)
            .and_then(|entry| entry.output())
            .map(|schema| WasmSchema { schema }))
    }
    #[wasm_bindgen(js_name=exampleOutput)]
    pub fn example_output(
        &self,
        operation_key: &str,
        key: &str,
    ) -> Result<Option<WasmJson>, JsValue> {
        Ok(self
            .handle
            .proof("document-conformance")?
            .operation(operation_key)
            .and_then(|entry| entry.example(key))
            .and_then(|entry| entry.output())
            .map(|value| WasmJson { value }))
    }
    #[wasm_bindgen(js_name=sourceData)]
    pub fn source_data(&self, key: &str) -> Result<Option<WasmJson>, JsValue> {
        Ok(self
            .handle
            .proof("document-conformance")?
            .source(key)
            .and_then(|entry| entry.data())
            .map(|value| WasmJson { value }))
    }
    #[wasm_bindgen(js_name=bindingData)]
    pub fn binding_data(&self, key: &str) -> Result<Option<WasmJson>, JsValue> {
        Ok(self
            .handle
            .proof("document-conformance")?
            .binding(key)
            .and_then(|entry| entry.data())
            .map(|value| WasmJson { value }))
    }
    pub fn references(
        &self,
        resources: &WasmResources,
        cancelled: bool,
        max_report_bytes: usize,
    ) -> String {
        self.document()
            .references(resources, cancelled, max_report_bytes)
    }
}
impl WasmDocument {
    /// Apply an atomic array of {op, pointer, value?} edits. Values stay exact JSON.
    /// The batch is admitted under the document's limits widened by exactly its
    /// own structure: two levels (its array and a row), and the envelope's bytes
    /// and nodes. The edit itself then applies the document's limits to the
    /// edited document, as in Rust.
    fn edit_batch(&mut self, edits: &str, envelope: Envelope) -> Result<(), JsValue> {
        use budget::ordinary::{self, Operation};
        let limits = self.handle.editable()?.limits();
        let mut batch = JsonLimits::default();
        batch.max_bytes = limits.max_bytes.saturating_add(envelope.bytes);
        batch.max_nodes = limits.max_nodes.saturating_add(envelope.nodes);
        batch.max_depth = limits.max_depth.saturating_add(ordinary::ENVELOPE_DEPTH);
        let input = JsonValue::parse_with_limits(edits, batch).map_err(admission_error)?;
        if input.has_duplicate_names() {
            return Err(edit_error(EditError::DuplicateMembers));
        }
        let rows = input
            .view()
            .elements()
            .ok_or_else(|| error("invalid-edits", "expected an edit array"))?;
        let mut values = Vec::new();
        let mut paths = Vec::new();
        for row in rows {
            let op = row.get(ordinary::OP).and_then(|v| v.as_str());
            let pointer = row
                .get(ordinary::POINTER)
                .filter(|v| v.kind() == JsonKind::String);
            let value = row.get(ordinary::VALUE);
            let extra = row.members().is_some_and(|mut members| {
                members.any(|member| {
                    member
                        .name
                        .as_str()
                        .is_none_or(|key| !ordinary::FIELDS.contains(&key.as_ref()))
                })
            });
            let operation =
                ordinary::operation(op.as_deref(), extra, pointer.is_some(), value.is_some())
                    .map_err(|(code, message)| error(code, message))?;
            let pointer = pointer.expect("checked edit pointer");
            // A pointer through a member name with an unpaired unit, as a
            // finding reports one, arrives as a JSON escape and stays exact.
            let pointer = match pointer.as_str() {
                Some(text) => Ok(text),
                None => Err(exact_json_value::backend::string_pointer(pointer)
                    .ok_or_else(|| edit_error(EditError::InvalidPointer))?),
            };
            let value = match operation {
                Operation::Set => Some(value.expect("checked set value").to_owned()),
                Operation::Remove => None,
            };
            paths.push(pointer);
            values.push(value);
        }
        let edits: Vec<_> = paths
            .iter()
            .zip(&values)
            .map(|(pointer, value)| {
                let pointer = match pointer {
                    Ok(text) => PointerRef::from(&**text),
                    Err(exact) => PointerRef::from(exact),
                };
                match value {
                    Some(value) => Edit::set_at(pointer, value.clone()),
                    None => Edit::remove_at(pointer),
                }
            })
            .collect();
        self.handle.edit(|document| document.edit(&edits))
    }
}
// The bytes and nodes of an edit batch's own structure, beside its values.
#[derive(Clone, Copy, Default)]
struct Envelope {
    bytes: usize,
    nodes: usize,
}
// An exceeded limit while admitting what an edit writes is the document's.
fn admission_error(error: InputError) -> JsValue {
    if error.kind() == InputErrorKind::Limit {
        edit_error(EditError::Input(error))
    } else {
        input_error(error)
    }
}
// Only the declared scalar projection crosses the metadata boundary. Borrow
// strings while encoding, generating only byte-backed text; no entry boxes or
// document references escape to JS.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct OperationMetadata<'a> {
    key: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tags: Option<Vec<Cow<'a, str>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    aliases: Option<Vec<Cow<'a, str>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deprecated: Option<bool>,
}
fn operation_metadata(view: &Operation) -> OperationMetadata<'_> {
    OperationMetadata {
        key: view.key(),
        description: view.description(),
        tags: view.tags().map(|items| items.collect()),
        aliases: view.aliases().map(|items| items.collect()),
        deprecated: view.deprecated(),
    }
}
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BindingMetadata<'a> {
    key: &'a str,
    operation_key: Cow<'a, str>,
    source_key: Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preference: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idempotent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deprecated: Option<bool>,
}
fn binding_metadata(view: &Binding) -> BindingMetadata<'_> {
    BindingMetadata {
        key: view.key(),
        operation_key: view.operation_key(),
        source_key: view.source_key(),
        description: view.description(),
        preference: view.preference(),
        idempotent: view.idempotent(),
        deprecated: view.deprecated(),
    }
}
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SourceMetadata<'a> {
    key: &'a str,
    kind: Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<Cow<'a, str>>,
}
fn source_metadata(view: &Source) -> SourceMetadata<'_> {
    SourceMetadata {
        key: view.key(),
        kind: view.kind(),
        description: view.description(),
    }
}
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DependencyMetadata<'a> {
    key: &'a str,
    operation_key: Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kinds: Option<Vec<Cow<'a, str>>>,
}
fn dependency_metadata(view: &Dependency) -> DependencyMetadata<'_> {
    DependencyMetadata {
        key: view.key(),
        operation_key: view.operation_key(),
        description: view.description(),
        kinds: view.kinds().map(|items| items.collect()),
    }
}
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ExampleMetadata<'a> {
    key: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<Cow<'a, str>>,
}
fn example_metadata(view: &Example) -> ExampleMetadata<'_> {
    ExampleMetadata {
        key: view.key(),
        description: view.description(),
    }
}
#[wasm_bindgen]
pub struct WasmResources {
    resources: ExternalSchemas,
}
impl std::fmt::Debug for WasmResources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmResources").finish_non_exhaustive()
    }
}

#[wasm_bindgen]
impl WasmResources {
    #[wasm_bindgen(constructor)]
    pub fn new() -> WasmResources {
        Self {
            resources: ExternalSchemas::default(),
        }
    }
    pub fn add(
        &self,
        uri: &str,
        value: &WasmJson,
        settings: Option<String>,
        cancelled: bool,
    ) -> Result<WasmResources, JsValue> {
        ExternalSchemas::new_with_limits(
            self.resources.iter().cloned().chain([ExternalSchema {
                uri: uri.into(),
                document: value.value.clone(),
            }]),
            &limits::preparation(settings)?,
            &control(cancelled),
        )
        .map(|resources| Self { resources })
        .map_err(|e| resource_error(&e))
    }
    #[must_use]
    pub fn retain(&self) -> WasmResources {
        Self {
            resources: self.resources.clone(),
        }
    }
    /// Locate a schema location, given as exact JSON text, in these resources.
    pub fn locate(&self, location: &str) -> Result<String, JsValue> {
        Ok(encoded(exact::json(
            &self.resources.locate(&schema_location(location)?),
        )))
    }
    /// Prepare one resource at its retrieval URI as its own schema root.
    #[cfg(feature = "json-schema-evaluator")]
    pub fn prepare(
        &self,
        uri: &str,
        limits: Option<String>,
        preparation: Option<String>,
        cancelled: bool,
    ) -> Result<WasmPreparation, JsValue> {
        let evaluator = evaluator(limits)?;
        Ok(WasmPreparation {
            preparation: Some(self.resources.prepare_with_control(
                uri,
                &evaluator,
                &limits::preparation(preparation)?,
                &control(cancelled),
            )),
        })
    }
}
impl Default for WasmResources {
    fn default() -> Self {
        Self::new()
    }
}
fn resource_error(failure: &ExternalSchemaError) -> JsValue {
    use ExternalSchemaErrorKind as K;
    let details = match &failure.kind {
        K::InvalidIdentity => json!({"kind":"invalid-identity"}),
        K::RepeatedIdentity => json!({"kind":"repeated-identity"}),
        K::DuplicateMembers => json!({"kind":"duplicate-members"}),
        K::Cancelled => json!({"kind":"cancelled"}),
        K::Limit { resource } => json!({"kind":"limit","resource":resource}),
        _ => return error("resource", failure),
    };
    let message = if matches!(failure.kind, K::Limit { .. }) {
        "external schema registration exceeded a preparation limit".to_owned()
    } else {
        failure.to_string()
    };
    JsValue::from_str(&encoded(
        json!({"code":"resource", "message":message, "details":details}),
    ))
}
/// Entries collected for one `ExternalSchemas::new`, so a set is admitted once
/// rather than rebuilt for each added resource.
#[wasm_bindgen]
#[derive(Default)]
pub struct WasmResourceEntries {
    resources: Vec<ExternalSchema>,
    identity_bytes: usize,
    refusal: Option<ExternalSchemaError>,
    limits: PreparationLimits,
}
impl std::fmt::Debug for WasmResourceEntries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmResourceEntries")
            .finish_non_exhaustive()
    }
}
#[wasm_bindgen]
impl WasmResourceEntries {
    #[wasm_bindgen(constructor)]
    pub fn new(settings: Option<String>) -> Result<WasmResourceEntries, JsValue> {
        Ok(Self {
            limits: limits::preparation(settings)?,
            ..Self::default()
        })
    }
    pub fn push(&mut self, uri: &str, value: &WasmJson) -> Result<(), JsValue> {
        if let Some(refusal) = &self.refusal {
            return Err(resource_error(refusal));
        }
        let limits = self.limits;
        let bytes = self.identity_bytes.checked_add(uri.len());
        if self.resources.len() >= limits.max_schema_nodes
            || bytes.is_none_or(|bytes| bytes > limits.max_identity_bytes)
        {
            // Only the refusal path runs registration here, preserving its exact
            // error precedence for the staged entries followed by this entry.
            let refusal = ExternalSchemas::new_with_limits(
                self.resources
                    .iter()
                    .cloned()
                    .chain(std::iter::once(ExternalSchema {
                        uri: uri.into(),
                        document: value.value.clone(),
                    })),
                &self.limits,
                &control(false),
            )
            .expect_err("staged resources exceed registration limits");
            let result = Err(resource_error(&refusal));
            self.refusal = Some(refusal);
            return result;
        }
        self.resources.push(ExternalSchema {
            uri: uri.into(),
            document: value.value.clone(),
        });
        self.identity_bytes = bytes.expect("checked staging bytes");
        Ok(())
    }
    /// Admit every collected entry as one set; the entries are taken.
    pub fn build(&mut self, cancelled: bool) -> Result<WasmResources, JsValue> {
        ExternalSchemas::new_with_limits(
            std::mem::take(&mut self.resources),
            &self.limits,
            &control(cancelled),
        )
        .map(|resources| WasmResources { resources })
        .map_err(|e| resource_error(&e))
    }
}
/// One original contextual schema, retaining its proved document revision.
#[wasm_bindgen]
pub struct WasmSchema {
    schema: Schema,
}
impl std::fmt::Debug for WasmSchema {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmSchema").finish_non_exhaustive()
    }
}
#[cfg(feature = "json-schema-evaluator")]
impl WasmSchema {
    fn prepare_in(
        &self,
        resources: &ExternalSchemas,
        limits: Option<String>,
        preparation: Option<String>,
        cancelled: bool,
    ) -> Result<WasmPreparation, JsValue> {
        let evaluator = evaluator(limits)?;
        Ok(WasmPreparation {
            preparation: Some(self.schema.prepare_with_control(
                &evaluator,
                resources,
                &limits::preparation(preparation)?,
                &control(cancelled),
            )),
        })
    }
}
#[wasm_bindgen]
impl WasmSchema {
    pub fn json(&self) -> WasmJson {
        WasmJson {
            value: self.schema.json(),
        }
    }
    /// Prepare without supplied resources, sharing one empty set.
    #[cfg(feature = "json-schema-evaluator")]
    pub fn prepare(
        &self,
        limits: Option<String>,
        preparation: Option<String>,
        cancelled: bool,
    ) -> Result<WasmPreparation, JsValue> {
        static EMPTY: std::sync::OnceLock<ExternalSchemas> = std::sync::OnceLock::new();
        self.prepare_in(
            EMPTY.get_or_init(ExternalSchemas::default),
            limits,
            preparation,
            cancelled,
        )
    }
    #[cfg(feature = "json-schema-evaluator")]
    #[wasm_bindgen(js_name=prepareWith)]
    pub fn prepare_with(
        &self,
        resources: &WasmResources,
        limits: Option<String>,
        preparation: Option<String>,
        cancelled: bool,
    ) -> Result<WasmPreparation, JsValue> {
        self.prepare_in(&resources.resources, limits, preparation, cancelled)
    }
    #[must_use]
    pub fn retain(&self) -> WasmSchema {
        Self {
            schema: self.schema.clone(),
        }
    }
}
/// A private transfer wrapper. Dropping it drops any untaken prepared schema.
#[cfg(feature = "json-schema-evaluator")]
#[wasm_bindgen]
pub struct WasmPreparation {
    preparation: Option<Result<PreparedSchema<DefaultValidator>, PreparationFailure>>,
}
#[cfg(feature = "json-schema-evaluator")]
impl std::fmt::Debug for WasmPreparation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmPreparation").finish_non_exhaustive()
    }
}

#[cfg(feature = "json-schema-evaluator")]
#[wasm_bindgen]
impl WasmPreparation {
    pub fn result(&self) -> String {
        match &self.preparation {
            Some(Ok(_)) => encoded(json!({"status":"ready"})),
            Some(Err(failure)) => object!("failure": exact::json(failure), "status": "refused"),
            None => encoded(json!({"status":"consumed"})),
        }
    }
    #[wasm_bindgen(js_name=takeSchema)]
    pub fn take_schema(&mut self) -> Option<WasmPrepared> {
        match self.preparation.take()? {
            Ok(prepared) => Some(WasmPrepared { prepared }),
            Err(_) => None,
        }
    }
}
#[cfg(feature = "json-schema-evaluator")]
#[wasm_bindgen]
pub struct WasmPrepared {
    prepared: PreparedSchema<DefaultValidator>,
}
#[cfg(feature = "json-schema-evaluator")]
impl std::fmt::Debug for WasmPrepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmPrepared").finish_non_exhaustive()
    }
}

#[cfg(feature = "json-schema-evaluator")]
#[wasm_bindgen]
impl WasmPrepared {
    pub fn evaluate(&self, value: &WasmJson, cancelled: bool) -> String {
        self.evaluate_value(&value.value, cancelled)
    }
    pub fn explain(&self, value: &WasmJson, cancelled: bool) -> String {
        self.explain_value(&value.value, cancelled)
    }
    fn evaluate_value(&self, value: &JsonValue, cancelled: bool) -> String {
        let outcome = if cancelled {
            self.prepared.evaluate_with_control(value, &control(true))
        } else {
            self.prepared.evaluate(value)
        };
        encoded(exact::json(&outcome))
    }
    fn explain_value(&self, value: &JsonValue, cancelled: bool) -> String {
        let outcome = if cancelled {
            self.prepared.explain_with_control(value, &control(true))
        } else {
            self.prepared.explain(value)
        };
        encoded(exact::json(&outcome))
    }
    #[wasm_bindgen(js_name=evaluateJson)]
    pub fn evaluate_json(&self, bytes: &[u8], cancelled: bool) -> Result<String, JsValue> {
        let value = JsonValue::parse(bytes).map_err(input_error)?;
        Ok(self.evaluate_value(&value, cancelled))
    }
    /// As [`Self::evaluate_json`], for text encoded into module memory directly.
    #[wasm_bindgen(js_name=evaluateJsonText)]
    pub fn evaluate_json_text(&self, text: &str, cancelled: bool) -> Result<String, JsValue> {
        self.evaluate_json(text.as_bytes(), cancelled)
    }
    /// Admit exact JSON and explain it without transferring an input owner.
    #[wasm_bindgen(js_name=explainJson)]
    pub fn explain_json(&self, bytes: &[u8], cancelled: bool) -> Result<String, JsValue> {
        let value = JsonValue::parse(bytes).map_err(input_error)?;
        Ok(self.explain_value(&value, cancelled))
    }
    /// As [`Self::explain_json`], for text encoded into module memory directly.
    #[wasm_bindgen(js_name=explainJsonText)]
    pub fn explain_json_text(&self, text: &str, cancelled: bool) -> Result<String, JsValue> {
        self.explain_json(text.as_bytes(), cancelled)
    }
    #[must_use]
    pub fn retain(&self) -> WasmPrepared {
        Self {
            prepared: self.prepared.clone(),
        }
    }
}
fn validation_report(assessment: &Result<DocumentValidation, VersionRefusal>) -> String {
    match assessment {
        Ok(v) => object!("report": exact::json(v.report()), "status": "report"),
        Err(e) => encoded(json!({"status":"version-refused", "refusal":e})),
    }
}

/// Without caller-supplied limits, use the byte, node and nesting limits of
/// `validate_document`, including its 10,000-level nesting cap. With limits,
/// use `validate_document_with_limits`. The bindings copy
/// the bytes into module memory once; a document the validation keeps holds that
/// copy as its text.
#[wasm_bindgen(js_name=validateBytes)]
pub fn validate_bytes(bytes: Vec<u8>, limits: Option<Vec<u32>>) -> Result<Vec<JsValue>, JsValue> {
    let validation = match limits {
        None => validate_document_owned(bytes),
        Some(limits) => validate_document_owned_with_limits(bytes, admission(&limits)?),
    };
    let mut result = vec![JsValue::from_str(&validation_report(&validation))];
    if let Some(proof) = validation.ok().and_then(|v| v.conformant()) {
        result.push(WasmConformantDocument::from_proof(proof).into());
    }
    Ok(result)
}
/// As [`validate_bytes`], for text encoded into module memory directly.
#[wasm_bindgen(js_name=validateText)]
pub fn validate_text(text: String, limits: Option<Vec<u32>>) -> Result<Vec<JsValue>, JsValue> {
    validate_bytes(text.into_bytes(), limits)
}
/// The default admission limits: bytes, nodes and nesting.
#[wasm_bindgen(js_name=jsonLimits)]
pub fn json_limits() -> Vec<u32> {
    limit_values(JsonLimits::default())
}
/// The default identity-byte allowance, which bounds the URI text the facade transfers.
#[wasm_bindgen(js_name=identityByteLimit)]
pub fn identity_byte_limit() -> u32 {
    u32::try_from(PreparationLimits::default().max_identity_bytes).unwrap_or(u32::MAX)
}
#[wasm_bindgen(js_name=versionPolicy)]
pub fn version_policy() -> String {
    encoded(
        json!({"authoring_version":AUTHORING_VERSION,"supported_line":SUPPORTED_LINE,"applied_spec_revision":APPLIED_SPEC_REVISION}),
    )
}
#[wasm_bindgen(js_name=checkVersion)]
pub fn check_version_bridge(version: &str) -> String {
    format!("{:?}", check_version(version)).to_lowercase()
}
#[wasm_bindgen(js_name=liveStorageOwners)]
pub fn live_storage_owners() -> usize {
    exact_json_value::backend::live_arenas()
}
/// Default reference-report text allowance.
#[wasm_bindgen(js_name=referenceLimits)]
pub fn reference_limits() -> usize {
    ReferenceLimits::default().max_report_bytes
}
/// Default retained finding count and generated-pointer byte allowance.
#[wasm_bindgen(js_name=validationLimits)]
pub fn validation_limits_bridge() -> Vec<usize> {
    let limits = ValidationLimits::default();
    vec![limits.max_findings, limits.max_pointer_bytes]
}
#[cfg(feature = "json-schema-evaluator")]
#[wasm_bindgen(js_name=evaluatorLimits)]
pub fn evaluator_limits() -> String {
    encoded(Limits::default())
}

#[wasm_bindgen]
pub fn endpoint(origin: &str, allow_http: Option<bool>) -> Result<String, JsValue> {
    openbindings_http_discovery::ClientOptions {
        allow_http: allow_http.unwrap_or(false),
        ..Default::default()
    }
    .endpoint(origin)
    .map_err(|e| error(e.code, e))
}
#[wasm_bindgen(js_name=discoveryDocumentUrl)]
pub fn discovery_document_url(url: &str, allow_http: Option<bool>) -> Result<String, JsValue> {
    openbindings_http_discovery::ClientOptions {
        allow_http: allow_http.unwrap_or(false),
        ..Default::default()
    }
    .document_url(url)
    .map_err(|e| error(e.code, e))
}
#[wasm_bindgen]
pub struct WasmDiscovery {
    // The discovery client's own judgment of a complete body: one validation.
    validation: Result<DocumentValidation, VersionRefusal>,
}
impl std::fmt::Debug for WasmDiscovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmDiscovery").finish_non_exhaustive()
    }
}

#[wasm_bindgen]
impl WasmDiscovery {
    /// Judge a complete body as Rust discovery does: under admission limits that
    /// admit the body bound when it exceeds the default byte limit, with default node and nesting limits.
    #[wasm_bindgen(constructor)]
    pub fn new(bytes: &[u8], max_document_bytes: u32) -> WasmDiscovery {
        let max_bytes = usize::try_from(max_document_bytes).unwrap_or(usize::MAX);
        let mut limits = JsonLimits::default();
        limits.max_bytes = max_bytes.max(JsonLimits::default().max_bytes);
        Self {
            validation: openbindings::validate_document_with_limits(bytes, limits),
        }
    }
    pub fn result(&self) -> String {
        match &self.validation {
            Ok(validation) => object!(
                "report": exact::json(validation.report()),
                "status": match validation.report().conclusion {
                    Conformance::Conformant if validation.conformant().is_some_and(|p| p.uses_native_references()) => "unsupported-native-references",
                    Conformance::Conformant => "found",
                    Conformance::NonConformant => "non-conformant",
                    Conformance::Undetermined => "undetermined",
                },
            ),
            Err(refusal) => encoded(json!({"status":"version-refused","refusal":refusal})),
        }
    }
    pub fn document(&self) -> Option<WasmDocument> {
        let document = self.validation.as_ref().ok()?.document()?;
        Some(WasmDocument {
            handle: DocumentHandle::new(document.clone()),
        })
    }
}
#[wasm_bindgen]
pub struct WasmPublication {
    publication: openbindings_http_discovery::Publication,
}
impl std::fmt::Debug for WasmPublication {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmPublication").finish_non_exhaustive()
    }
}

#[wasm_bindgen]
impl WasmPublication {
    #[wasm_bindgen(constructor)]
    pub fn new(
        document: &WasmConformantDocument,
        allow_origin: &str,
    ) -> Result<WasmPublication, JsValue> {
        openbindings_http_discovery::Publication::new(
            &document.handle.proof("publication-conformance")?,
            openbindings_http_discovery::PublicationOptions {
                allow_origin: match allow_origin {
                    "*" => openbindings_http_discovery::AllowOrigin::Any,
                    "" => openbindings_http_discovery::AllowOrigin::Omit,
                    "null" => openbindings_http_discovery::AllowOrigin::Null,
                    origin => openbindings_http_discovery::AllowOrigin::Exact(origin.into()),
                },
            },
        )
        .map(|publication| Self { publication })
        .map_err(|e| error(e.code, e))
    }
    pub fn metadata(&self, method: &str, path: &str) -> String {
        let response = self.publication.respond(method, path);
        encoded(json!({"status":response.status,"headers":response.headers}))
    }
    pub fn body(&self, method: &str, path: &str) -> Vec<u8> {
        self.publication.respond(method, path).body.to_vec()
    }
}

fn edit_error(error: EditError) -> JsValue {
    JsValue::from_str(&encoded(
        json!({"status":"edit-error", "code":error.code(), "message":error.to_string()}),
    ))
}

#[cfg(test)]
mod proof_mutation_tests {
    use super::*;
    #[test]
    fn local_proof_and_report_share_one_default_assessment() {
        let raw = r##"{"openbindings":"0.2.0","operations":{"go":{"$ref":"#/x-op"}},"x-op":{}}"##;
        let owner = WasmDocument::parse_text(raw.into(), None).unwrap();
        let transfer = owner.validate();
        drop(owner);
        let assessment = transfer
            .handle
            .assessment
            .as_deref()
            .expect("captured assessment");
        assert_eq!(transfer.report(), validation_report(assessment));
        let proof = transfer.take_conformant().unwrap();
        assert!(transfer.take_conformant().is_none());
        drop(transfer);
        assert!(proof.retains_native_chains().unwrap());
        assert_eq!(proof.to_bytes(), raw.as_bytes());
    }

    #[test]
    fn proof_revision_has_no_mutable_document_even_in_an_editor_wrapper() {
        // The shared ABI layout does not grant editing authority.
        let document =
            Document::parse(r#"{"openbindings":"0.2.0","name":"certified","operations":{}}"#)
                .unwrap();
        let proof =
            WasmConformantDocument::from_proof(document.validate().unwrap().conformant().unwrap());
        let before = proof.to_bytes();
        let mut substituted = WasmDocument {
            handle: proof.handle,
        };
        assert!(substituted.handle.editable_document().is_none());
        assert_eq!(substituted.to_bytes(), before);
        let proof = WasmConformantDocument {
            handle: substituted.handle,
        };
        let mut independent = proof.document();
        independent
            .handle
            .edit(|document| {
                document.edit(&[Edit::set(
                    &["name"],
                    JsonValue::parse(r#""changed""#).unwrap(),
                )])
            })
            .unwrap();
        assert_eq!(proof.to_bytes(), before);
        let mut consumed = proof.into_inner();
        consumed
            .handle
            .edit(|document| {
                document.edit(&[Edit::set(
                    &["name"],
                    JsonValue::parse(r#""edited""#).unwrap(),
                )])
            })
            .unwrap();
    }
}

#[cfg(test)]
mod location_transfer_tests {
    use super::*;
    #[test]
    fn reports_and_locations_keep_pointers_through_unpaired_names() {
        // A JSON tree cannot hold this finding's pointer; the bridge writes
        // its exact escape, which a JavaScript host parses back exactly.
        let text = r#"{"openbindings":"0.2.0","operations":{},"x":{"\ud800":{"k":0,"k":1}}}"#;
        let report = validation_report(&validate_document_owned(text.as_bytes().to_vec()));
        assert!(report.starts_with(r#"{"report":{"#));
        assert!(report.contains(r#""pointer":"/x/\ud800/k""#), "{report}");
        let value = WasmJson::parse_text(text.into(), None).unwrap();
        let name = value
            .value
            .at("/x")
            .unwrap()
            .members()
            .unwrap()
            .next()
            .unwrap();
        let metadata = WasmJson {
            value: name.value.to_owned(),
        }
        .metadata();
        assert!(metadata.contains(r#""pointer":"/x/\ud800""#), "{metadata}");
    }
    #[test]
    fn instance_pointers_are_located_on_demand_as_exact_text() {
        let value = WasmJson::parse_text("{\"\\ud800\":[1,\n\"x\"]}".into(), None).unwrap();
        assert_eq!(
            value.locate(r#""/\ud800/1""#).unwrap(),
            r#"{"pointer":"/\ud800/1","byte_offset":14,"line":2,"byte_column":1}"#
        );
        assert_eq!(value.locate(r#""/x""#).unwrap(), "null");
    }
    #[test]
    fn schema_locations_cross_as_exact_text() {
        let uri = "https://example.test/schema";
        let resources = WasmResources::new()
            .add(
                uri,
                &WasmJson::parse_text(r#"{"$defs":{"\ud800":{"type":"string"}}}"#.into(), None)
                    .unwrap(),
                None,
                false,
            )
            .unwrap();
        let located = resources
            .locate(&format!(
                r#"{{"retrieval_uri":"{uri}","pointer":"/$defs/\ud800/type"}}"#
            ))
            .unwrap();
        assert_eq!(
            located,
            r#"{"pointer":"/$defs/\ud800/type","byte_offset":27,"line":1,"byte_column":28}"#
        );
        assert_eq!(
            resources
                .locate(r#"{"retrieval_uri":null,"pointer":"/$defs"}"#)
                .unwrap(),
            "null"
        );
        let document = Document::parse(
            "{\"openbindings\":\"0.2.0\",\n\"operations\":{\"op\":{\"input\":{\"type\":\"string\"}}}}",
        )
        .unwrap();
        let proof =
            WasmConformantDocument::from_proof(document.validate().unwrap().conformant().unwrap());
        assert_eq!(
            proof
                .locate(r#"{"retrieval_uri":null,"pointer":"/operations/op/input/type"}"#)
                .unwrap(),
            r#"{"pointer":"/operations/op/input/type","byte_offset":61,"line":2,"byte_column":37}"#
        );
    }
}

// Eager direct transfer. Lengths are UTF-16 code units in the transferred text,
// never pointers. Only present metadata is copied; no JSON parse or owners.
#[wasm_bindgen(inline_js = r#"
export function operationPacked(key, text, sizes, flags, aliasCount, tagCount) {
    let offset = 0, index = 0, description, aliases, tags;
    if (flags & 1) { const length = sizes[index++]; description = text.slice(0, length); offset = length; }
    if (flags & 2) {
        aliases = new Array(aliasCount);
        for (let i = 0; i < aliasCount; i++) { const end = offset + sizes[index++]; aliases[i] = text.slice(offset, end); offset = end; }
        Object.freeze(aliases);
    }
    if (flags & 4) {
        tags = new Array(tagCount);
        for (let i = 0; i < tagCount; i++) { const end = offset + sizes[index++]; tags[i] = text.slice(offset, end); offset = end; }
        Object.freeze(tags);
    }
    const deprecated = flags & 8 ? !!(flags & 16) : undefined;
    if (flags & 1 && flags & 2 && flags & 4 && flags & 8)
        return Object.freeze({key, description, aliases, tags, deprecated});
    const record = {key};
    if (flags & 1) record.description = description;
    if (flags & 2) record.aliases = aliases;
    if (flags & 4) record.tags = tags;
    if (flags & 8) record.deprecated = deprecated;
    return Object.freeze(record);
}
export function operationScalars(key, description, deprecated) {
    if (description === undefined)
        return deprecated === undefined ? Object.freeze({key}) : Object.freeze({key, deprecated});
    return deprecated === undefined ? Object.freeze({key, description}) : Object.freeze({key, description, deprecated});
}
"#)]
extern "C" {
    #[wasm_bindgen(js_name=operationPacked)]
    fn operation_packed(
        key: &JsValue,
        text: &str,
        sizes: &[u32],
        flags: u32,
        alias_count: u32,
        tag_count: u32,
    ) -> JsValue;
    #[wasm_bindgen(js_name=operationScalars)]
    fn operation_scalars(
        key: &JsValue,
        description: Option<&str>,
        deprecated: Option<bool>,
    ) -> JsValue;
}
fn operation_direct(view: &Operation, js_key: &JsValue) -> JsValue {
    let aliases = view.aliases();
    let tags = view.tags();
    let description = view.description();
    let deprecated = view.deprecated();
    if aliases.is_none() && tags.is_none() {
        return operation_scalars(js_key, description.as_deref(), deprecated);
    }
    let alias_count = aliases.as_ref().map_or(0, |items| items.len());
    let tag_count = tags.as_ref().map_or(0, |items| items.len());
    let flags = u32::from(description.is_some())
        | (u32::from(aliases.is_some()) << 1)
        | (u32::from(tags.is_some()) << 2)
        | (u32::from(deprecated.is_some()) << 3)
        | (u32::from(deprecated.unwrap_or(false)) << 4);
    let mut text = String::with_capacity(64);
    let mut sizes = Vec::with_capacity(1 + alias_count + tag_count);
    let mut add = |value: &str| {
        text.push_str(value);
        sizes.push(if value.is_ascii() {
            value.len()
        } else {
            value.encode_utf16().count()
        } as u32);
    };
    if let Some(description) = description {
        add(&description);
    }
    for value in aliases.into_iter().flatten() {
        add(&value);
    }
    for value in tags.into_iter().flatten() {
        add(&value);
    }
    operation_packed(
        js_key,
        &text,
        &sizes,
        flags,
        alias_count as u32,
        tag_count as u32,
    )
}

/// Use the same no-resource native selector for detached routing views.
#[wasm_bindgen(js_name=canTransferInterface)]
pub fn can_transfer_interface(text: String) -> Option<bool> {
    let document = openbindings::Document::parse_owned(text.into_bytes()).ok()?;
    openbindings::native_references::native_entries_self_contained(&document)
}

/// Project exact input text to host offsets and decoded member names.
#[wasm_bindgen(js_name=scanInvocationJson)]
pub fn scan_invocation_json(
    text: String,
    depth: u32,
    duplicates: u32,
    mode: u32,
    names: Vec<String>,
) -> Vec<u32> {
    exact_json_value::scan_for_host(text, depth as usize, duplicates, mode, &names)
}

#[wasm_bindgen(js_name=cancelledValue)]
pub fn cancelled_value() -> String {
    encoded(exact::json(&ValueOutcome::NoVerdict {
        detail: Cancelled.into(),
    }))
}

/// Detached evaluator facts have no document admission budget. A numeric
/// bound must be exactly one number with no surrounding whitespace.
#[wasm_bindgen(js_name=diagnosticToken)]
pub fn diagnostic_token(text: String, number: bool) -> bool {
    let mut limits = JsonLimits::default();
    limits.max_bytes = usize::MAX;
    limits.max_nodes = u32::MAX as usize;
    limits.max_depth = usize::MAX;
    let len = text.len();
    JsonValue::parse_owned_with_limits(text.into_bytes(), limits).is_ok_and(|value| {
        !number || (value.kind() == JsonKind::Number && value.text().len() == len)
    })
}
