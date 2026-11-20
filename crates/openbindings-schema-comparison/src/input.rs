use openbindings::{JsonValue, Schema};
use std::{
    fmt,
    sync::{Arc, Mutex},
};

/// Reusable exact document context. Indexing is lazy and charged to the call
/// that needs it. Only completed successful entries are retained; refusals and
/// cancellation leave the context usable. No reference causes I/O.
#[derive(Clone)]
pub struct ComparisonContext {
    pub(crate) data: Arc<ContextData>,
    pub(crate) index: Arc<Mutex<crate::reference::Index>>,
}
#[derive(Clone)]
pub(crate) struct ContextData {
    pub(crate) document: JsonValue,
    pub(crate) base: Option<String>,
    pub(crate) resources: Vec<(String, JsonValue)>,
}

impl fmt::Debug for ComparisonContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComparisonContext").finish_non_exhaustive()
    }
}
impl ComparisonContext {
    /// Retain a document root, which may be a non-OBI source carrier.
    pub fn new(document: JsonValue) -> Self {
        Self {
            data: Arc::new(ContextData {
                document,
                base: None,
                resources: Vec::new(),
            }),
            index: Arc::default(),
        }
    }

    /// Set an absolute initial base for a standalone schema root. Ignored for
    /// an OpenBindings document root: its document resource cannot be named by
    /// a caller-supplied URI. Changing configuration starts a fresh index.
    #[must_use]
    pub fn with_base(mut self, base: impl Into<String>) -> Self {
        Arc::make_mut(&mut self.data).base = Some(base.into());
        self.index = Arc::default();
        self
    }
    /// Supply external content under an absolute URI with no nonempty fragment.
    /// Duplicate supplied identities fail comparison rather than being overwritten.
    /// Registration identity and reached canonical aliases follow the evaluator's
    /// `ExternalSchemas` policy; unused alias conflicts are allowed.
    #[must_use]
    pub fn with_resource(mut self, uri: impl Into<String>, document: JsonValue) -> Self {
        Arc::make_mut(&mut self.data)
            .resources
            .push((uri.into(), document));
        self.index = Arc::default();
        self
    }
    /// Select an exact schema, retaining this context independently of its owner.
    /// Membership is by node identity, not JSON equality: a separately parsed
    /// copy of the document or one of its schemas is a detached input.
    /// A non-OBI selection inherits its enclosing resource's dialect through
    /// JSON ancestry, including members that are not schema keywords. Every OBI
    /// position uses 2020-12. Detached schemas keep their own root's dialect.
    /// Detached schemas and selections outside configured schema positions have
    /// private call-local declarations; selecting a value never adds it to the
    /// persistent document index.
    /// Call-local declarations do not override configured declarations. A reached
    /// URI or anchor declared by distinct occurrences is ambiguous and fails with
    /// `InvalidReference`, even if the occurrences have identical JSON content.
    /// Pointer references still start at the configured document unless the
    /// selected schema declares its own resource with `$id`.
    pub fn schema(&self, schema: JsonValue) -> SchemaInput {
        SchemaInput {
            schema,
            context: self.clone(),
        }
    }
    /// Borrow the exact document root.
    pub fn document(&self) -> &JsonValue {
        &self.data.document
    }
    /// Estimate heap bytes this context keeps alive now.
    ///
    /// Includes the complete exact source arenas of the root and supplied
    /// resources, configured URI buffers, and completed reference indexes. Uses
    /// existing capacities without building indexes or doing comparison work.
    /// Each shared source arena is counted once within this context; clones
    /// return the same estimate. Summing estimates of separate owners, including
    /// a document and its context or two contexts sharing resources, overcounts
    /// their shared allocations.
    ///
    /// This is neither resident memory nor the bytes freed by dropping one handle.
    /// Excludes allocator overhead and Wasm memory growth. Tree node occupancy
    /// is estimated, as in [`openbindings::Document::retained_bytes`]. Later
    /// comparisons or source-location lookups can grow retained indexes; call
    /// again to include that growth. Concurrent lookups can change the estimate
    /// while it is being computed. This is not a hard memory admission bound.
    pub fn retained_bytes(&self) -> usize {
        use openbindings_internal_json::backend;
        let mut arenas = std::collections::BTreeSet::new();
        let sources = std::iter::once(&self.data.document)
            .chain(self.data.resources.iter().map(|(_, value)| value))
            .filter(|value| arenas.insert(backend::occurrence(value.view()).0))
            .map(backend::retained_bytes)
            .sum::<usize>();
        size_of::<ContextData>()
            + size_of::<Mutex<crate::reference::Index>>()
            + 4 * size_of::<usize>() // Two Arc headers.
            + sources
            + self.data.base.as_ref().map_or(0, String::capacity)
            + backend::vec_bytes(&self.data.resources)
            + self.data.resources.iter().map(|(uri, _)| uri.capacity()).sum::<usize>()
            + self.index.lock().expect("comparison index").retained_bytes()
    }
}
/// One exact schema and its reusable document context. An omitted slot is None.
#[derive(Clone)]
pub struct SchemaInput {
    pub(crate) schema: JsonValue,
    pub(crate) context: ComparisonContext,
}
impl fmt::Debug for SchemaInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SchemaInput").finish_non_exhaustive()
    }
}
impl SchemaInput {
    /// Retain a selected schema and its containing document root. For repeated
    /// comparisons, create inputs through one ComparisonContext instead.
    /// A schema equal to but not the same node as the document is detached,
    /// as described by [`ComparisonContext::schema`]. Clone the same `JsonValue`
    /// for both arguments when selecting a standalone root as its own document.
    pub fn new(schema: JsonValue, document: JsonValue) -> Self {
        ComparisonContext::new(document).schema(schema)
    }
    /// Set the absolute starting base for a standalone schema root. Ignored for
    /// an OpenBindings document root, as in [`ComparisonContext::with_base`].
    #[must_use]
    pub fn with_base(mut self, base: impl Into<String>) -> Self {
        self.context = self.context.with_base(base);
        self
    }
    /// Supply exact external content without fetching it.
    #[must_use]
    pub fn with_resource(mut self, uri: impl Into<String>, document: JsonValue) -> Self {
        self.context = self.context.with_resource(uri, document);
        self
    }
    /// Borrow the selected exact schema without normalizing it.
    pub fn schema(&self) -> &JsonValue {
        &self.schema
    }
    /// Borrow the root used by fragment-only references.
    pub fn document(&self) -> &JsonValue {
        self.context.document()
    }
    /// Borrow the reusable context retained by this input.
    pub fn context(&self) -> &ComparisonContext {
        &self.context
    }
}
impl From<&Schema> for SchemaInput {
    fn from(schema: &Schema) -> Self {
        Self::new(schema.json(), schema.document().document().value().clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ComparisonLimits, identical};
    use openbindings_internal_json::backend;

    #[test]
    fn context_debug_identifies_its_shape_without_source_data() {
        let private = "nonpublic-schema-marker";
        let document = JsonValue::parse(format!(r#"{{"const":"{private}"}}"#)).unwrap();
        let context = ComparisonContext::new(document.clone());
        let selection = context.schema(document);
        for (text, expected) in [
            (format!("{context:?}"), "ComparisonContext"),
            (format!("{selection:?}"), "SchemaInput"),
        ] {
            assert!(text.starts_with(expected));
            assert!(!text.contains(private));
        }
    }

    #[test]
    fn retained_input_sums_all_owned_storage_and_counts_each_arena_once() {
        let root = JsonValue::parse(r#"{"$ref":"https://schema.test/a#text"}"#).unwrap();
        let supplied =
            JsonValue::parse(r#"{"$defs":{"value":{"$anchor":"text","type":"string"}}}"#).unwrap();
        let mut base = String::with_capacity(96);
        base.push_str("https://schema.test/root");
        let mut uri = String::with_capacity(128);
        uri.push_str("https://schema.test/a");
        let context = ComparisonContext::new(root.clone())
            .with_base(base)
            .with_resource(uri, supplied.clone())
            .with_resource("https://schema.test/b", supplied.clone());
        let selection = context.schema(root.clone());
        assert!(
            identical(
                Some(&selection),
                Some(&selection),
                &ComparisonLimits::default()
            )
            .unwrap()
        );

        let index = context.index.lock().unwrap().retained_bytes();
        assert!(index > 0);
        let uri_bytes: usize = context
            .data
            .resources
            .iter()
            .map(|(uri, _)| uri.capacity())
            .sum();
        let owned_buffers = [
            backend::retained_bytes(&root),
            backend::retained_bytes(&supplied),
            context.data.base.as_ref().unwrap().capacity(),
            context.data.resources.capacity() * size_of::<(String, JsonValue)>(),
            uri_bytes,
            index,
        ];
        let fixed_storage = size_of::<ContextData>()
            + size_of::<Mutex<crate::reference::Index>>()
            + 2 * size_of::<(usize, usize)>();
        assert_eq!(
            context.retained_bytes(),
            fixed_storage + owned_buffers.into_iter().sum::<usize>()
        );
    }
}
