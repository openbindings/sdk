//! Lookup storage derived from a conformant immutable document. The indexes own
//! exact entry values, never another independently mutable document model.
use super::*;

pub(crate) type Namespace = BTreeMap<Arc<str>, JsonValue>;
pub(crate) type NamespaceCache = OnceLock<Option<Namespace>>;

pub(crate) fn namespace(parent: JsonRef<'_>, field: &str) -> Option<Namespace> {
    parent.get(field).map(|value| {
        value
            .members()
            .expect("conformant namespace")
            .map(|member| {
                (
                    Arc::from(member.name.as_str().expect("conformant scalar key")),
                    member.value.to_owned(),
                )
            })
            .collect()
    })
}

pub(crate) struct OperationEntry {
    pub value: JsonValue,
    pub examples: NamespaceCache,
}
pub(crate) struct Operations {
    pub entries: BTreeMap<Arc<str>, OperationEntry>,
    pub names: BTreeMap<Arc<str>, Arc<str>>,
}
impl Operations {
    pub fn new(value: JsonRef<'_>) -> Self {
        Self::from_entries(namespace(value, "operations").expect("conformant operations"))
    }
    pub fn from_entries(entries: Namespace) -> Self {
        let mut names = BTreeMap::new();
        let entries = entries
            .into_iter()
            .map(|(key, value)| {
                let previous = names.insert(key.clone(), key.clone());
                debug_assert!(
                    previous.is_none(),
                    "conformance establishes one name namespace"
                );
                if let Some(aliases) = value.get("aliases") {
                    for alias in aliases.elements().expect("conformant aliases") {
                        let previous = names.insert(
                            Arc::from(alias.as_str().expect("conformant alias")),
                            key.clone(),
                        );
                        debug_assert!(
                            previous
                                .as_deref()
                                .is_none_or(|other| other == key.as_ref()),
                            "each identifier has one owner"
                        );
                    }
                }
                (
                    key,
                    OperationEntry {
                        value,
                        examples: OnceLock::new(),
                    },
                )
            })
            .collect();
        Self { entries, names }
    }
}

pub(crate) struct Bindings {
    pub entries: Option<Namespace>,
    pub operations: BTreeMap<Arc<str>, Vec<Arc<str>>>,
}
impl Bindings {
    pub fn new(value: JsonRef<'_>) -> Self {
        Self::from_entries(namespace(value, "bindings"))
    }
    pub fn from_entries(entries: Option<Namespace>) -> Self {
        let mut operations: BTreeMap<Arc<str>, Vec<Arc<str>>> = BTreeMap::new();
        if let Some(entries) = &entries {
            for (key, value) in entries {
                let operation = value
                    .get("operation")
                    .and_then(JsonRef::as_str)
                    .expect("conformant operation key");
                if let Some(keys) = operations.get_mut(&*operation) {
                    keys.push(key.clone());
                } else {
                    operations.insert(Arc::from(operation), vec![key.clone()]);
                }
            }
        }
        Self {
            entries,
            operations,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_namespaces_and_retained_entries_have_no_owner_cycle() {
        let doc = Document::parse(r#"{"openbindings":"0.2.0","operations":{"op":{"examples":{"e":{"input":null}}}},"sources":{"s":{"kind":"k"}},"bindings":{"b":{"operation":"op","source":"s"}},"dependencies":{"d":{"operation":"op"}}}"#).unwrap();
        let weak = Arc::downgrade(&doc.inner);
        let proof = doc.validate().unwrap().conformant().unwrap();
        let op = proof.operation("op").unwrap();
        let example = op.example("e").unwrap();
        let binding = op.bindings().remove(0);
        let source = binding.source();
        let dependency = proof.dependency("d").unwrap();
        drop((doc, proof, op, example, binding, source));
        assert!(weak.upgrade().is_some());
        assert_eq!(dependency.operation().key(), "op");
        drop(dependency);
        assert!(weak.upgrade().is_none());
    }
}
