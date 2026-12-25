//! Report observer for draft replay. Compare the full public draft report
//! independently of the qualification observer's smaller result vocabulary.
use base64::{Engine, engine::general_purpose::STANDARD};
use openbindings::native_references as nd;
use serde_json::{Value, json};
use std::io::{self, BufRead};

fn bytes(entry: &Value) -> Vec<u8> {
    STANDARD
        .decode(entry["documentBase64"].as_str().unwrap())
        .unwrap()
}

// Compare physical sites for every typed entry, including nested examples,
// without interpreting values or taking identities from the expected data.
fn inspect(proof: &openbindings::ConformantDocument) -> Value {
    let mut chains = Vec::new();
    let mut schemas = Vec::new();
    let mut record = |entry: nd::Entry<'_>| {
        let chain = proof.native_chain(entry).expect("proved entry");
        assert!(chain.stop().is_none());
        let sites: Vec<_> = chain
            .sites()
            .map(|(uri, value)| json!({"uri":uri, "location":value.location()}))
            .collect();
        chains.push(sites);
    };
    for op in proof.operations() {
        record(nd::Entry::Operation(op.key()));
        for example in op.examples().unwrap_or_default() {
            record(nd::Entry::Example(op.key(), example.key()));
        }
        for (side, schema) in [("input", op.input()), ("output", op.output())] {
            if let Some(s) = schema {
                schemas.push(json!({"operation":op.key(), "side":side,
                    "uri":s.native_uri(), "location":s.json().location()}));
            }
        }
    }
    for s in proof.sources().unwrap_or_default() {
        record(nd::Entry::Source(s.key()));
    }
    for b in proof.bindings().unwrap_or_default() {
        record(nd::Entry::Binding(b.key()));
    }
    for d in proof.dependencies().unwrap_or_default() {
        record(nd::Entry::Dependency(d.key()));
    }
    json!({"chains":chains,"schemas":schemas,"uses_native_references":proof.uses_native_references()})
}

fn observe(request: &Value) -> Value {
    let given = &request["given"];
    let input = bytes(given);
    let resources: Vec<_> = given["nativeResources"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["unavailable"] != true)
        .map(|r| {
            let uri = r["uri"].as_str().unwrap().to_owned();
            if r["absent"] == true {
                nd::NativeResource::Absent { uri }
            } else {
                nd::NativeResource::Present {
                    uri,
                    bytes: bytes(r),
                }
            }
        })
        .collect();
    let assessment = match nd::assess(&input, resources, nd::Limits::default()) {
        Ok(a) => a,
        Err(nd::Error::Version(refusal)) => return json!({"refusal":refusal}),
        Err(e) => panic!("unexpected registration failure: {e}"),
    };
    assert_eq!(assessment.as_bytes(), input);
    let mut report = json!(assessment.report());
    for (row, finding) in report["findings"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .zip(&assessment.report().findings)
    {
        // Ordinary serde replaces unpaired units. Carry exact JSON tokens
        // separately so the independent judge can decode them without loss.
        if let Some(pointer) = finding.location.as_ref().and_then(|l| l.pointer()) {
            row["location"]["pointer"] = json!(pointer.to_exact_json());
        }
    }
    let proof = assessment.conformant().map(|p| {
        assert!(p.retains_native_chains());
        assert_eq!(p.as_bytes(), input);
        inspect(&p)
    });
    json!({"report":report,"proof":proof})
}

fn main() {
    for line in io::stdin().lock().lines() {
        let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
        println!(
            "{}",
            json!({"id":request["id"],"executed":true,"draft":observe(&request)})
        );
    }
}
