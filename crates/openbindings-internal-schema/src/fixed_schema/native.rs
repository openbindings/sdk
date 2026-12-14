//! Native draft qualification schema. The pinned document check remains independent.
//! Use the original arena for both the consumer and individual selected nodes.
use super::*;

#[derive(Clone, Copy, Debug)]
pub enum Shape {
    Consumer,
    Reference,
    Operation,
    Source,
    Binding,
    Dependency,
    Example,
}

impl Shape {
    pub fn accepts(self, at: JsonRef<'_>) -> Result<bool, String> {
        static CHECKS: OnceLock<[Compiled; 7]> = OnceLock::new();
        let checks = CHECKS.get_or_init(|| {
            let schema: Value = serde_json::from_str(include_str!("native-draft.json"))
                .expect("packaged native draft schema");
            [
                "",
                "NativeReference",
                "Operation",
                "SourceEntry",
                "BindingEntry",
                "DependencyEntry",
                "OperationExample",
            ]
            .map(|name| {
                if name.is_empty() {
                    compile(&schema, BTreeMap::new())
                } else {
                    compile(
                        &serde_json::json!({
                            "$defs": schema["$defs"],
                            "$ref": format!("#/$defs/{name}")
                        }),
                        BTreeMap::new(),
                    )
                }
            })
        });
        let check = checks[self as usize].as_ref().map_err(Clone::clone)?;
        Ok(backend::fixed_strings(|| valid(check, at)))
    }
}
