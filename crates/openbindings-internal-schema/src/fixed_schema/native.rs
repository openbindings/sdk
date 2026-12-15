//! The consumer and selected native objects share the same schema and fact plan.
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

pub(super) const ROOTS: [&str; 6] = [
    "#/$defs/NativeReference",
    "#/$defs/Operation",
    "#/$defs/SourceEntry",
    "#/$defs/BindingEntry",
    "#/$defs/DependencyEntry",
    "#/$defs/OperationExample",
];
impl Shape {
    pub fn check(self, at: JsonRef<'_>, max_problems: usize) -> Result<Problems<'_>, String> {
        if matches!(self, Shape::Consumer) {
            return check_at(
                at,
                document().as_ref().map_err(Clone::clone)?,
                Some("#"),
                true,
                max_problems,
                |_, _| false,
            );
        }
        static CHECKS: OnceLock<[Compiled; 6]> = OnceLock::new();
        let checks = CHECKS.get_or_init(|| {
            let schema: Value =
                serde_json::from_str(include_str!("../../schemas/openbindings.schema.json"))
                    .expect("packaged document schema");
            ROOTS.map(|pointer| {
                compile(
                    &serde_json::json!({ "$defs": schema["$defs"], "$ref": pointer }),
                    BTreeMap::new(),
                )
            })
        });
        let index = self as usize - 1;
        let check = checks[index].as_ref().map_err(Clone::clone)?;
        check_at(at, check, Some(ROOTS[index]), true, max_problems, |_, _| {
            false
        })
    }
}
