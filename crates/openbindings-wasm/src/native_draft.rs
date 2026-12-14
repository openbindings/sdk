//! Local draft bridge. TypeScript supplies exact data and a host preflight
//! signal. Registration, model selection and all evidence belong to Rust.
use super::*;
use openbindings::native_draft as nd;

#[wasm_bindgen(js_name = nativeDraftLimits)]
pub fn native_draft_limits() -> Result<Vec<u32>, JsValue> {
    let l = nd::Limits::default();
    [
        l.max_resources,
        l.max_resource_bytes,
        l.max_hops,
        l.max_reference_bytes,
        l.max_work_bytes,
        l.max_findings,
        l.max_pointer_bytes,
    ]
    .into_iter()
    .map(|n| u32::try_from(n).map_err(|_| invalid_limits()))
    .collect()
}

fn invalid_limits() -> JsValue {
    error(
        "invalid-native-limits",
        "Expected seven unsigned 32-bit limits.",
    )
}

fn limits(values: Vec<u32>) -> Result<nd::Limits, JsValue> {
    let fields: [u32; 7] = values.try_into().map_err(|_| invalid_limits())?;
    let mut l = nd::Limits::default();
    let [count, bytes, hops, references, work, findings, pointers] =
        fields.map(|n| usize::try_from(n).map_err(|_| invalid_limits()));
    l.max_resources = count?;
    l.max_resource_bytes = bytes?;
    l.max_hops = hops?;
    l.max_reference_bytes = references?;
    l.max_work_bytes = work?;
    l.max_findings = findings?;
    l.max_pointer_bytes = pointers?;
    Ok(l)
}

/// One temporary ordered set. Empty bytes are always a representation.
/// Over-budget sets never cross the host boundary.
#[wasm_bindgen]
pub struct WasmNativeInput {
    resources: Vec<nd::Resource>,
    limited: bool,
    limits: nd::Limits,
}

impl std::fmt::Debug for WasmNativeInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmNativeInput").finish_non_exhaustive()
    }
}

impl WasmNativeInput {
    fn take(&mut self) -> nd::Resources {
        if self.limited {
            nd::Resources::Limited
        } else {
            std::mem::take(&mut self.resources).into()
        }
    }
}

#[wasm_bindgen]
impl WasmNativeInput {
    #[wasm_bindgen(constructor)]
    pub fn new(values: Vec<u32>, limited: bool) -> Result<WasmNativeInput, JsValue> {
        Ok(Self {
            resources: Vec::new(),
            limited,
            limits: limits(values)?,
        })
    }

    pub fn present(&mut self, uri: String, bytes: Vec<u8>) {
        self.resources.push(nd::Resource::Present { uri, bytes });
    }

    pub fn absent(&mut self, uri: String) {
        self.resources.push(nd::Resource::Absent { uri });
    }

    pub fn assess(&mut self, bytes: Vec<u8>) -> Result<WasmNativeAssessment, JsValue> {
        assessment(nd::assess(&bytes, self.take(), self.limits))
    }

    #[wasm_bindgen(js_name = assessDocument)]
    pub fn assess_document(
        &mut self,
        document: &WasmDocument,
    ) -> Result<WasmNativeAssessment, JsValue> {
        assessment(
            document
                .handle
                .document()
                .assess_native_draft(self.take(), self.limits),
        )
    }
}

fn assessment(result: Result<nd::Assessment, nd::Error>) -> Result<WasmNativeAssessment, JsValue> {
    let result = match result {
        Ok(a) => Ok(a),
        Err(nd::Error::Version(v)) => Err(v),
        Err(nd::Error::Registration(e)) => {
            let message = match e {
                nd::RegistrationError::InvalidKey => "Expected a fragmentless absolute URI.",
                nd::RegistrationError::RepeatedKey => "Duplicate native resource URI.",
            };
            return Err(error("invalid-native-resource", message));
        }
    };
    Ok(WasmNativeAssessment { result })
}

#[wasm_bindgen]
pub struct WasmNativeAssessment {
    result: Result<nd::Assessment, VersionRefusal>,
}

impl std::fmt::Debug for WasmNativeAssessment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmNativeAssessment")
            .finish_non_exhaustive()
    }
}

impl WasmNativeAssessment {
    fn assessed(&self) -> Result<&nd::Assessment, JsValue> {
        self.result
            .as_ref()
            .map_err(|_| error("version-refused", "No draft assessment."))
    }
}

#[wasm_bindgen]
impl WasmNativeAssessment {
    pub fn report(&self) -> String {
        match &self.result {
            Err(reason) => object!("status": "version-refused", "refusal": reason),
            Ok(a) => object!("status": "assessed", "report": exact::json(a.report())),
        }
    }

    #[wasm_bindgen(js_name = toBytes)]
    pub fn to_bytes(&self) -> Result<Vec<u8>, JsValue> {
        Ok(self.assessed()?.as_bytes().to_vec())
    }

    #[wasm_bindgen(js_name = retainedBytes)]
    pub fn retained_bytes(&self) -> Result<usize, JsValue> {
        Ok(self.assessed()?.retained_bytes())
    }

    pub fn conformant(&self) -> Result<Option<WasmConformantDocument>, JsValue> {
        Ok(self
            .assessed()?
            .conformant()
            .map(WasmConformantDocument::from_proof))
    }

    #[wasm_bindgen(js_name = nativeChain)]
    pub fn native_chain(
        &self,
        kind: &str,
        key: &str,
        operation: &str,
        index: Option<u32>,
    ) -> Result<String, JsValue> {
        chain(self.assessed()?.chain(entry(kind, key, operation)?), index)
    }
}

#[wasm_bindgen]
impl WasmConformantDocument {
    #[wasm_bindgen(js_name = nativeChain)]
    pub fn native_chain(
        &self,
        kind: &str,
        key: &str,
        operation: &str,
        index: Option<u32>,
    ) -> Result<String, JsValue> {
        let proof = self.handle.proof("document-conformance")?;
        chain(proof.native_chain(entry(kind, key, operation)?), index)
    }

    #[wasm_bindgen(js_name = isNativeDraft)]
    pub fn is_native_draft(&self) -> Result<bool, JsValue> {
        Ok(self.handle.proof("document-conformance")?.is_native_draft())
    }

    #[wasm_bindgen(js_name = usesNativeReferences)]
    pub fn uses_native_references(&self) -> Result<bool, JsValue> {
        Ok(self
            .handle
            .proof("document-conformance")?
            .uses_native_references())
    }

    #[wasm_bindgen(js_name = retainedBytes)]
    pub fn retained_bytes(&self) -> Result<usize, JsValue> {
        Ok(self.handle.proof("document-conformance")?.retained_bytes())
    }
}

#[wasm_bindgen]
impl WasmSchema {
    #[wasm_bindgen(js_name = physicalLocation)]
    pub fn physical_location(&self) -> String {
        encoded(exact::json(&self.schema.json().location()))
    }

    #[wasm_bindgen(js_name = nativeUri)]
    pub fn native_uri(&self) -> Option<String> {
        self.schema.native_uri().map(str::to_owned)
    }
}

fn entry<'a>(kind: &str, key: &'a str, operation: &'a str) -> Result<nd::Entry<'a>, JsValue> {
    Ok(match kind {
        "operation" => nd::Entry::Operation(key),
        "source" => nd::Entry::Source(key),
        "binding" => nd::Entry::Binding(key),
        "dependency" => nd::Entry::Dependency(key),
        "example" => nd::Entry::Example(operation, key),
        _ => return Err(error("invalid-native-entry", "Unknown entry kind.")),
    })
}

// Generate only one site's coordinates on demand. Repeating a long carrier
// URI at every hop in an eager report could amplify small input quadratically.
fn chain(chain: Option<nd::Chain<'_>>, index: Option<u32>) -> Result<String, JsValue> {
    let Some(chain) = chain else {
        return Ok("null".into());
    };
    if let Some(i) = index {
        let i = usize::try_from(i)
            .map_err(|_| error("invalid-native-index", "Invalid chain index."))?;
        return Ok(match chain.sites().nth(i) {
            Some((uri, value)) => object!("uri": uri, "location": exact::json(&value.location())),
            None => "null".into(),
        });
    }
    Ok(object!("length": chain.sites().len(), "stop": chain.stop().map(stop)))
}

fn stop(reason: &nd::Stop) -> serde_json::Value {
    use nd::{Gap, Stop, Violation};
    let (kind, code) = match reason {
        Stop::Incomplete(gap) => (
            "incomplete",
            match gap {
                Gap::Unavailable => "unavailable",
                Gap::AdmissionLimit => "admission-limit",
                Gap::ResourceLimit => "resource-limit",
                Gap::HopLimit => "hop-limit",
                Gap::ByteLimit => "reference-byte-limit",
                Gap::WorkLimit => "work-limit",
            },
        ),
        Stop::Invalid(violation) => (
            "invalid",
            match violation {
                Violation::Input(e) => e.code(),
                Violation::DuplicateMember => "duplicate-member",
                Violation::UnpairedSurrogate => "unpaired-surrogate",
                Violation::ExpectedObject => "expected-object",
                Violation::ReferenceShape => "reference-shape",
                Violation::Uri => "reference-uri",
                Violation::Pointer => "reference-pointer",
                Violation::AbsentResource => "absent-resource",
                Violation::Missing => "missing-target",
                Violation::Cycle => "reference-cycle",
            },
        ),
    };
    json!({"kind": kind, "code": code})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_limit_slots_and_whole_set_signal() {
        assert_eq!(
            limits(native_draft_limits().unwrap()).unwrap(),
            nd::Limits::default()
        );
        let l = limits(vec![1, 2, 3, 4, 5, 6, u32::MAX]).unwrap();
        assert_eq!(
            [
                l.max_resources,
                l.max_resource_bytes,
                l.max_hops,
                l.max_reference_bytes,
                l.max_work_bytes,
                l.max_findings,
                l.max_pointer_bytes
            ],
            [1, 2, 3, 4, 5, 6, 4_294_967_295]
        );
        let mut input = WasmNativeInput::new(native_draft_limits().unwrap(), true).unwrap();
        let raw = br#"{"openbindings":"0.2.0","operations":{"run":{"$ref":"urn:op"}}}"#;
        let result = input.assess(raw.to_vec()).unwrap();
        assert_eq!(result.to_bytes().unwrap(), raw);
        assert!(result.conformant().unwrap().is_none());
        let info = result.native_chain("operation", "run", "", None).unwrap();
        let info: serde_json::Value = serde_json::from_str(&info).unwrap();
        assert_eq!(info["stop"]["code"], "resource-limit");
    }

    #[test]
    fn exact_draft_finding_retains_unpaired_pointer() {
        let mut input = WasmNativeInput::new(native_draft_limits().unwrap(), false).unwrap();
        input.present("urn:op".into(), br#"{"\udc00":true}"#.to_vec());
        let raw = br#"{"openbindings":"0.2.0","operations":{"run":{"$ref":"urn:op"}}}"#;
        let result = input.assess(raw.to_vec()).unwrap();
        let report = result.report();
        assert!(report.contains(r#""uri":"urn:op""#));
        assert!(report.contains(r#""pointer":"/\udc00""#), "{report}");
    }
}
