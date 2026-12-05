//! Original-schema queries for an application evaluator. Nodes retain their inventory.
use super::*;

#[wasm_bindgen]
#[derive(Clone, Debug)]
pub struct WasmSchemaNode {
    environment: SchemaEnvironment,
    node: SchemaNode,
}

fn root(
    request: EvaluationRequest<'_>,
    settings: Option<String>,
) -> Result<WasmSchemaNode, JsValue> {
    let environment = request
        .environment(&limits::preparation(settings)?, &NeverCancelled)
        .map_err(|failure| JsValue::from_str(&encoded(exact::json(&failure))))?;
    Ok(WasmSchemaNode {
        node: environment.root(),
        environment,
    })
}

#[wasm_bindgen]
impl WasmSchema {
    pub fn environment(
        &self,
        resources: &WasmResources,
        settings: Option<String>,
    ) -> Result<WasmSchemaNode, JsValue> {
        root(
            EvaluationRequest {
                root: SchemaRoot::Contained(&self.schema),
                external_schemas: &resources.resources,
            },
            settings,
        )
    }
}

#[wasm_bindgen]
impl WasmResources {
    pub fn environment(
        &self,
        uri: &str,
        settings: Option<String>,
    ) -> Result<WasmSchemaNode, JsValue> {
        root(
            EvaluationRequest {
                root: SchemaRoot::Supplied(uri),
                external_schemas: &self.resources,
            },
            settings,
        )
    }
}

fn resolution_failure(failure: ResolutionFailure) -> JsValue {
    JsValue::from_str(&object!("cause": failure.kind, "origin": exact::json(&failure.origin)))
}

#[wasm_bindgen]
impl WasmSchemaNode {
    pub fn metadata(&self) -> String {
        let base = match self.node.resource_base() {
            ResourceBase::Named(uri) => json!({"kind":"named","uri":uri}),
            ResourceBase::DocumentResource => json!({"kind":"document-resource"}),
            ResourceBase::Invalid => json!({"kind":"invalid"}),
        };
        object!("origin": exact::json(self.node.origin()), "resource_base": base,
            "resource_root": exact::json(&self.node.resource_root().map(|node| node.origin().clone())),
            "dialect": self.node.dialect())
    }
    pub fn value(&self) -> String {
        self.node.value().text().into()
    }
    pub fn source(&self) -> String {
        self.node.source().text().into()
    }
    pub fn subschema(&self, path: &str) -> Result<WasmSchemaNode, JsValue> {
        let pointer = JsonValue::parse(path)
            .ok()
            .and_then(|v| openbindings_internal_json::backend::string_pointer(v.view()))
            .ok_or_else(|| {
                resolution_failure(ResolutionFailure {
                    kind: ResolutionFailureKind::NotSchemaLocation,
                    origin: Some(self.node.origin().clone()),
                })
            })?;
        self.node
            .subschema_at(&pointer)
            .map(|node| self.wrap(node))
            .map_err(resolution_failure)
    }
    pub fn resolve(&self, reference: &str) -> Result<WasmReferenceTarget, JsValue> {
        self.environment
            .resolve(&self.node, reference)
            .map(|target| WasmReferenceTarget {
                node: self.wrap(target.schema),
                dynamic_anchor: target.dynamic_anchor,
            })
            .map_err(resolution_failure)
    }
    #[wasm_bindgen(js_name = dynamicAnchor)]
    pub fn dynamic_anchor(&self, name: &str) -> Result<Option<WasmSchemaNode>, JsValue> {
        self.environment
            .dynamic_anchor(&self.node.resource(), name)
            .map(|node| node.map(|node| self.wrap(node)))
            .map_err(resolution_failure)
    }
}
impl WasmSchemaNode {
    fn wrap(&self, node: SchemaNode) -> Self {
        Self {
            environment: self.environment.clone(),
            node,
        }
    }
}

#[wasm_bindgen]
pub struct WasmReferenceTarget {
    node: WasmSchemaNode,
    dynamic_anchor: Option<String>,
}
impl std::fmt::Debug for WasmReferenceTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmReferenceTarget")
            .finish_non_exhaustive()
    }
}
#[wasm_bindgen]
impl WasmReferenceTarget {
    #[wasm_bindgen(js_name = dynamicAnchor)]
    pub fn dynamic_anchor(&self) -> Option<String> {
        self.dynamic_anchor.clone()
    }
    pub fn node(&self) -> WasmSchemaNode {
        self.node.clone()
    }
}
