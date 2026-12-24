//! Source pull from a recorded schema, through the SDK's checked `pull_source`, which
//! also validates the document with every addition in it. Nothing is dialed here: the
//! address belongs to nobody. Pulls that reflect are in `reflection.rs`.
use std::{net::SocketAddr, time::Duration};

use grpc_sdk_bridge_trial::{Host, PullProblem, Puller, Reach};
use openbindings::{ConformantDocument, Document, JsonValue};
use openbindings_source_pull::{
    CancellationToken, PullError, PullFailure, PullRequest, SourcePullerExt as _,
};
use serde_json::{Value, json};

const STOCK: &str = include_str!("../../adapter/tests/fixtures/stock.obi.json");
const LOCATION: &str = "grpc://127.0.0.1:1";

fn document(value: &Value) -> ConformantDocument {
    let text = JsonValue::parse(value.to_string()).expect("JSON");
    let validation = Document::from_json(text).validate().expect("0.2");
    validation.conformant().expect("a conformant document")
}

fn stock() -> Value {
    serde_json::from_str(&STOCK.replace(":PORT", ":1")).expect("the fixture")
}

/// A document with one source and nothing pulled yet.
fn bare(content: &Value) -> Value {
    json!({
        "openbindings": "0.2.0",
        "operations": {},
        "sources": {"rpc": {
            "kind": "local.grpc.ac13",
            "data": {"location": LOCATION, "content": content},
        }},
    })
}

fn content() -> Value {
    stock()["sources"]["rpc"]["data"]["content"].clone()
}

struct Pulled {
    additions: Value,
    report: Value,
    /// The document with every addition and no proposal.
    document: Value,
}
impl Pulled {
    fn existing(&self, what: &str, key: &str) -> &Value {
        let rows = self.report["existing"].as_array().expect("rows");
        let row = rows.iter().find(|row| row[what] == key);
        row.unwrap_or_else(|| panic!("no {what} row {key} in {rows:#?}"))
    }
    fn statuses(&self) -> Vec<&str> {
        let rows = self.report["existing"].as_array().expect("rows").iter();
        rows.map(|row| row["status"].as_str().unwrap()).collect()
    }
}

async fn attempt(document: &Value, prefix: &str) -> Result<Pulled, PullError<PullProblem>> {
    let mut request = PullRequest::new(self::document(document), "rpc");
    if !prefix.is_empty() {
        request = request.with_key_prefix(prefix).expect("a prefix");
    }
    let nobody: SocketAddr = "127.0.0.1:1".parse().unwrap();
    let puller = Puller::new(Host::new(Reach::Only(nobody), Duration::from_secs(1)));
    let outcome = puller
        .pull_source(request, CancellationToken::new())
        .await?;
    let (result, after) = outcome.into_pulled().expect("no context is needed");
    let read = |text: &str| serde_json::from_str::<Value>(text).unwrap();
    let mut value = read(&result.value().value().text());
    Ok(Pulled {
        additions: value["additions"].take(),
        report: value["report"].take(),
        document: read(&after.value().text()),
    })
}

async fn pull(document: &Value) -> Pulled {
    match attempt(document, "").await {
        Ok(pulled) => pulled,
        Err(PullError::Provider(PullFailure::Operational(problem))) => panic!("{problem}"),
        Err(error) => panic!("{error:?}"),
    }
}

#[tokio::test]
async fn a_source_with_nothing_pulled_gets_every_method() {
    let pulled = pull(&bare(&content())).await;
    assert_eq!(
        pulled.additions["operations"]["local.b1.Stock.Lookup"],
        json!({
            "input": {"$ref": "#/schemas/local.b1.Item"},
            "output": {"$ref": "#/schemas/local.b1.StockLevel"},
        })
    );
    assert_eq!(
        pulled.additions["schemas"]["local.b1.StockLevel"],
        json!({
            "type": "object",
            "properties": {
                "count": {"type": "integer", "minimum": i32::MIN, "maximum": i32::MAX},
            },
            "additionalProperties": false,
        })
    );
    assert_eq!(
        pulled.additions["bindings"]["local.b1.Stock.Watch.rpc"],
        json!({
            "operation": "local.b1.Stock.Watch",
            "source": "rpc",
            "data": {"selector": "local.b1.Stock/Watch"},
        })
    );
    // What the operation cannot say about each method, in the order added.
    let codes = pulled.report["added"].as_array().unwrap().iter();
    let codes: Vec<_> = codes
        .map(|row| (&row["operation"], &row["notices"][0]["code"]))
        .collect();
    assert_eq!(
        codes,
        [
            (
                &json!("local.b1.Stock.Collect"),
                &json!("grpc.client-streaming")
            ),
            (
                &json!("local.b1.Stock.Exchange"),
                &json!("grpc.bidirectional-streaming")
            ),
            (
                &json!("local.b1.Stock.Lookup"),
                &json!("grpc.absent-at-default")
            ),
            (
                &json!("local.b1.Stock.Watch"),
                &json!("grpc.server-streaming")
            ),
        ]
    );

    // A second pull has nothing to add and nothing to change.
    let again = pull(&pulled.document).await;
    assert_eq!(again.additions, json!({}));
    assert_eq!(again.statuses(), ["current"; 7]);
    assert_eq!(again.document, pulled.document);
}

#[tokio::test]
async fn what_the_author_wrote_is_kept_and_only_reported() {
    let mut document = pull(&bare(&content())).await.document;
    let operations = &mut document["operations"];
    // Text is the author's, and so is a name.
    operations["local.b1.Stock.Lookup"]["description"] = json!("How many are left?");
    let mut watch = operations["local.b1.Stock.Watch"].take();
    operations
        .as_object_mut()
        .unwrap()
        .remove("local.b1.Stock.Watch");
    watch["aliases"] = json!(["local.b1.Stock.Watch"]);
    operations["watch"] = watch;
    document["bindings"]["local.b1.Stock.Watch.rpc"]["operation"] = json!("watch");
    let pulled = pull(&document).await;
    assert_eq!(pulled.statuses(), ["current"; 7]);
    assert_eq!(pulled.additions, json!({}));

    // A narrower input is an edit the puller would not write. It proposes, and waits.
    document["operations"]["local.b1.Stock.Lookup"]["input"] = json!({
        "type": "object", "properties": {"sku": {"type": "string", "maxLength": 8}},
    });
    let pulled = pull(&document).await;
    let row = pulled.existing("binding", "local.b1.Stock.Lookup.rpc");
    assert_eq!(row["status"], "stale");
    assert_eq!(
        row["proposal"],
        json!({"input": {"$ref": "#/schemas/local.b1.Item"}})
    );
    assert_eq!(pulled.document, document);

    // An edited schema is reported once, at the schema, and not at each user of it.
    document["schemas"]["local.b1.StockLevel"]["properties"]["count"]["minimum"] = json!(0);
    let pulled = pull(&document).await;
    let row = pulled.existing("schema", "local.b1.StockLevel");
    assert_eq!(row["status"], "stale");
    assert_eq!(
        pulled.existing("binding", "local.b1.Stock.Watch.rpc")["status"],
        "current"
    );
    // A method whose binding is gone is offered again, but not over that edit.
    let bindings = document["bindings"].as_object_mut().unwrap();
    bindings.remove("local.b1.Stock.Watch.rpc").unwrap();
    let pulled = pull(&document).await;
    assert_eq!(pulled.additions, json!({}));
    let omitted = &pulled.report["omitted"][0];
    assert_eq!(omitted["status"], "conflict");
    assert_eq!(omitted["existing"], "schemas/local.b1.StockLevel");
}

#[tokio::test]
async fn an_operation_that_already_fits_is_reused() {
    let mut document = pull(&bare(&content())).await.document;
    let bindings = document["bindings"].as_object_mut().unwrap();
    bindings.remove("local.b1.Stock.Lookup.rpc").unwrap();
    let pulled = pull(&document).await;
    let added = &pulled.report["added"];
    assert_eq!(added.as_array().unwrap().len(), 1);
    assert_eq!(added[0]["reused"], true);
    assert!(pulled.additions.get("operations").is_none());

    // One that does not fit is the author's to decide.
    document["operations"]["local.b1.Stock.Lookup"] = json!({"input": {"type": "string"}});
    let pulled = pull(&document).await;
    assert_eq!(pulled.additions, json!({}));
    let omitted = &pulled.report["omitted"][0];
    assert_eq!(omitted["status"], "conflict");
    assert_eq!(omitted["existing"], "operations/local.b1.Stock.Lookup");
    assert!(omitted["offered"]["input"].is_object());
}

#[tokio::test]
async fn a_prefix_goes_before_every_key_and_reference() {
    let pulled = attempt(&bare(&content()), "shop_").await.expect("a report");
    for section in ["operations", "schemas", "bindings"] {
        let entries = pulled.additions[section].as_object().unwrap();
        assert!(
            entries.keys().all(|key| key.starts_with("shop_")),
            "{section}"
        );
    }
    assert_eq!(
        pulled.additions["operations"]["shop_local.b1.Stock.Lookup"]["input"],
        json!({"$ref": "#/schemas/shop_local.b1.Item"})
    );
}

#[tokio::test]
async fn a_binding_to_a_method_that_is_gone_is_not_removed() {
    let mut document = stock();
    document["bindings"]["lookup.rpc"]["data"] = json!({"selector": "local.b1.Stock/Find"});
    let pulled = pull(&document).await;
    let row = pulled.existing("binding", "lookup.rpc");
    assert_eq!(row["status"], "unmatched");
    assert_eq!(
        row["message"],
        "The schema declares no method local.b1.Stock/Find."
    );
    // The other three say `{"type": "object"}`, which is the author's looser word.
    assert_eq!(
        pulled.existing("binding", "watch.rpc")["proposal"]["output"],
        json!({"$ref": "#/schemas/local.b1.StockLevel"})
    );
    // The proposals need schemas, and the free method is offered with its own.
    assert!(pulled.additions["schemas"]["local.b1.Item"].is_object());
    assert!(pulled.document["bindings"]["lookup.rpc"].is_object());
}

fn field(name: &str, number: i32, of: &str) -> Value {
    let label = "LABEL_OPTIONAL";
    if of.starts_with("TYPE_") {
        json!({"name": name, "number": number, "label": label, "type": of})
    } else {
        json!({"name": name, "number": number, "label": label, "type": "TYPE_MESSAGE", "typeName": of})
    }
}
fn list(mut field: Value) -> Value {
    field["label"] = json!("LABEL_REPEATED");
    field
}

/// The forms ProtoJSON gives a value, each in one field.
fn wide() -> Value {
    let mut size = field("size", 9, "TYPE_ENUM");
    size["typeName"] = json!(".w.Size");
    let mut tea = field("tea", 10, "TYPE_STRING");
    tea["oneofIndex"] = json!(0);
    let mut coffee = field("coffee", 11, "TYPE_BOOL");
    coffee["oneofIndex"] = json!(0);
    json!({"file": [{
        "name": "w.proto", "package": "w", "syntax": "proto3",
        "messageType": [{
            "name": "Order",
            "field": [
                field("order_id", 1, "TYPE_INT64"),
                field("weight", 2, "TYPE_DOUBLE"),
                field("label", 3, "TYPE_BYTES"),
                field("parent", 4, ".w.Order"),
                list(field("lines", 5, ".w.Line")),
                list(field("by_shelf", 6, ".w.Order.ByShelfEntry")),
                size, tea, coffee,
            ],
            "oneofDecl": [{"name": "drink"}],
            "nestedType": [{
                "name": "ByShelfEntry",
                "field": [field("key", 1, "TYPE_UINT32"), field("value", 2, ".w.Line")],
                "options": {"mapEntry": true},
            }],
        }, {"name": "Line", "field": [field("text", 1, "TYPE_STRING")]}],
        "enumType": [{"name": "Size", "value": [
            {"name": "SMALL", "number": 0}, {"name": "LARGE", "number": 1},
        ]}],
        "service": [{"name": "Orders", "method": [
            {"name": "Place", "inputType": ".w.Order", "outputType": ".w.Order",
             "options": {"deprecated": true}},
        ]}],
        "sourceCodeInfo": {"location": [
            {"path": [6, 0, 2, 0], "span": [1, 0, 1], "leadingComments": " Places one order.\n"},
        ]},
    }]})
}

#[tokio::test]
async fn each_form_of_a_value_has_its_schema() {
    let pulled = pull(&bare(&wide())).await;
    let line = json!({"$ref": "#/schemas/w.Line"});
    assert_eq!(
        pulled.additions["schemas"]["w.Order"]["properties"],
        json!({
            "orderId": {"type": "string", "format": "int64"},
            "weight": {"anyOf": [
                {"type": "number"},
                {"type": "string", "enum": ["NaN", "Infinity", "-Infinity"]},
            ]},
            "label": {"type": "string", "contentEncoding": "base64"},
            "parent": {"$ref": "#/schemas/w.Order"},
            "lines": {"type": "array", "items": line},
            "byShelf": {"type": "object", "additionalProperties": line},
            "size": {"$ref": "#/schemas/w.Size"},
            "tea": {"type": "string"},
            "coffee": {"type": "boolean"},
        })
    );
    assert_eq!(
        pulled.additions["schemas"]["w.Size"]["anyOf"][0],
        json!({"type": "string", "enum": ["SMALL", "LARGE"]})
    );
    assert_eq!(
        pulled.additions["operations"]["w.Orders.Place"]["description"],
        "Places one order."
    );
    let added = &pulled.report["added"][0];
    assert_eq!(added["notices"][0]["code"], "grpc.deprecated");
    // Neither `parent` nor what a oneof holds: those are absent only when they are not set.
    assert_eq!(added["notices"][1]["code"], "grpc.absent-at-default");
    assert_eq!(
        added["notices"][1]["details"]["members"],
        json!(["orderId", "weight", "label", "lines", "byShelf", "size"])
    );
    let lossy = added["lossy"].as_array().unwrap().iter();
    let lossy: Vec<_> = lossy
        .map(|row| row["reasonCode"].as_str().unwrap())
        .collect();
    assert_eq!(
        lossy,
        [
            "base64-text",
            "integer-text",
            "map-key-form",
            "oneof-exclusivity"
        ]
    );
    assert_eq!(pull(&pulled.document).await.statuses(), ["current"; 4]);
}

/// Compilers allow it in proto2 and refuse it in proto3.
#[tokio::test]
async fn two_fields_with_one_json_name_are_said_plainly() {
    let set = |syntax: &str| {
        let mut set = wide();
        set["file"][0]["syntax"] = json!(syntax);
        let (mut one, mut two) = (field("a_b", 2, "TYPE_BOOL"), field("aB", 3, "TYPE_STRING"));
        one["jsonName"] = json!("aB");
        two["jsonName"] = json!("aB");
        let line = set["file"][0]["messageType"][1]["field"].as_array_mut();
        line.unwrap().extend([one, two]);
        bare(&set)
    };
    let pulled = pull(&set("proto2")).await;
    assert_eq!(
        pulled.additions["schemas"]["w.Line"]["properties"]["aB"],
        json!({"anyOf": [{"type": "boolean"}, {"type": "string"}]})
    );
    let lossy = pulled.report["added"][0]["lossy"].to_string();
    assert!(lossy.contains("json-name-shared"), "{lossy}");
    assert!(lossy.contains("w.Line.aB"), "{lossy}");
    assert!(matches!(
        attempt(&set("proto3"), "").await,
        Err(PullError::Provider(PullFailure::Operational(
            PullProblem::Schema(_)
        )))
    ));
}

/// What a compiler wrote. The edition decides what its enums hold, and a required field, a
/// group and an extension each have their place in the schema.
#[tokio::test]
async fn every_edition_is_offered_with_what_its_features_say() {
    let offered = |set: &'static str| async move {
        let set: Value = serde_json::from_str(set).expect("a set");
        pull(&bare(&set)).await.additions
    };
    macro_rules! set {
        ($name:literal) => {
            include_str!(concat!("../../adapter/tests/editions/", $name, ".json"))
        };
    }
    let closed = json!({"type": "string", "enum": ["KIND_UNSPECIFIED"]});
    let additions = offered(set!("edition2023_features")).await;
    assert_eq!(additions["schemas"]["matrix.Kind"], closed);

    let mut open: Value = serde_json::from_str(set!("edition2023_features")).unwrap();
    open["file"][0]["enumType"][0]["options"] = json!({});
    let additions = pull(&bare(&open)).await.additions;
    assert_eq!(
        additions["schemas"]["matrix.Kind"]["anyOf"][1]["type"],
        "integer"
    );

    for (set, required) in [
        (set!("edition2023_required"), true),
        (set!("proto2_required"), true),
        (set!("edition2024_default"), false),
        (set!("edition2023_delimited"), false),
        (set!("proto2_group"), false),
        (set!("proto2_extension"), true),
        (set!("mixed_2023_root"), false),
        (set!("mixed_2024_rider"), false),
    ] {
        let additions = offered(set).await;
        let methods = additions["operations"].as_object().expect("operations");
        assert!(methods.contains_key("matrix.Probe.Call"), "{methods:?}");
        let schemas = additions["schemas"].to_string();
        assert_eq!(schemas.contains("\"required\":["), required, "{schemas}");
    }
    let extended = offered(set!("proto2_extension")).await["schemas"].to_string();
    assert!(extended.contains("\"[matrix."), "{extended}");
}

#[tokio::test]
async fn source_data_that_is_not_grpcs_is_refused_in_words() {
    let problem = |data: Value| async move {
        let mut document = bare(&content());
        document["sources"]["rpc"]["data"] = data;
        match attempt(&document, "").await {
            Err(PullError::Provider(PullFailure::Operational(problem))) => problem.to_string(),
            Ok(_) => panic!("a report"),
            Err(error) => panic!("{error:?}"),
        }
    };
    assert_eq!(
        problem(json!({})).await,
        "source data needs a location, such as \"grpc://127.0.0.1:50051\""
    );
    assert_eq!(
        problem(json!({"location": LOCATION, "url": "x"})).await,
        "source data has no member \"url\""
    );
    problem(json!({"location": "http://127.0.0.1:1"})).await;
    problem(json!({"location": LOCATION, "content": null})).await;
}
