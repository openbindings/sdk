//! Charge each source, physical embedding and shared terminal exactly once.
//! Site values and URI handles borrow the charged arenas and registration keys.
//! Read only initialized caches. No operation here performs JSON admission.
use super::*;
use backend::{btree_bytes, vec_bytes};
use std::collections::HashSet;

const ARC: usize = 2 * size_of::<usize>();

fn entries(map: &Entries) -> usize {
    btree_bytes(map)
        + map
            .iter()
            .map(|(key, item)| ARC + key.len() + vec_bytes(&item.path))
            .sum::<usize>()
}

// Cached namespaces reuse their entry map's keys and physical values.
fn namespace_cache(cache: &NamespaceCache) -> usize {
    cache.get().and_then(Option::as_ref).map_or(0, btree_bytes)
}

impl Effective {
    fn embeddings(&self, mut visit: impl FnMut(&Document)) {
        let mut seen = HashSet::new();
        let documents = self.consumer_environment.iter().chain(
            self.operations
                .values()
                .filter_map(|entry| entry.operation.as_ref().map(|op| &op.embedding)),
        );
        for doc in documents {
            if !Arc::ptr_eq(&doc.inner, &self.snapshot.consumer.inner)
                && seen.insert(Arc::as_ptr(&doc.inner))
            {
                visit(doc);
            }
        }
    }

    pub(super) fn retained_bytes(&self) -> usize {
        let mut bytes = size_of::<Self>()
            + ARC
            + self.snapshot.consumer.retained_bytes()
            + btree_bytes(&self.snapshot.resources);
        for (key, resource) in &self.snapshot.resources {
            bytes += ARC + key.len();
            match resource {
                native::Resource::Bytes(raw, cache) => {
                    bytes += raw.len();
                    if let Some(Ok(value)) = cache.get() {
                        bytes += backend::retained_bytes(value);
                    }
                }
                #[cfg(test)]
                native::Resource::Representation(parsed) => {
                    if let Ok(value) = parsed {
                        bytes += backend::retained_bytes(value);
                    }
                }
                native::Resource::Absent => {}
            }
        }
        self.embeddings(|doc| bytes += doc.retained_without_source());
        for map in [
            &self.operations,
            &self.bindings,
            &self.dependencies,
            &self.sources,
        ] {
            bytes += entries(map);
        }
        let mut seen = HashSet::new();
        for entry in self.operations.values() {
            if let Some(op) = &entry.operation
                && seen.insert(Arc::as_ptr(op))
            {
                bytes += ARC
                    + size_of::<AdoptedOperation>()
                    + entries(&op.examples)
                    + namespace_cache(&op.example_index);
            }
        }
        if let Some(ops) = self.indexes.operations.get() {
            bytes += btree_bytes(&ops.entries) + btree_bytes(&ops.names);
            for name in ops.names.keys() {
                if !ops.entries.contains_key(name) {
                    bytes += ARC + name.len();
                }
            }
        }
        if let Some(bindings) = self.indexes.bindings.get() {
            bytes += bindings.entries.as_ref().map_or(0, btree_bytes)
                + btree_bytes(&bindings.operations);
            for (key, values) in &bindings.operations {
                bytes += ARC + key.len() + vec_bytes(values);
            }
        }
        bytes + namespace_cache(&self.indexes.sources) + namespace_cache(&self.indexes.dependencies)
    }
}
impl ConformantDocument {
    /// Estimate currently retained snapshot storage, including supplied native resources,
    /// parsed representations, physical schema environments, chains and typed
    /// indexes. Clones and entries share the snapshot. Count it once. As with
    /// [`Document::retained_bytes`], excludes separately owned evaluator resources
    /// and allocator overhead. This is neither a peak measurement nor a limit.
    pub fn retained_bytes(&self) -> usize {
        self.effective.as_ref().map_or_else(
            || self.document().retained_bytes(),
            |model| model.retained_bytes(),
        )
    }

    pub(crate) fn visit_physical_documents(&self, mut visit: impl FnMut(&Document)) {
        visit(self.document());
        if let Some(model) = &self.effective {
            model.embeddings(visit);
        }
    }
}
