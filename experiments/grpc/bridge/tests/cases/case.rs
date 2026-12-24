//! A case as `kind/format.json` describes it. A member that is not known here is an error, so
//! nothing a case says is passed over.
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    process::Command,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use grpc_kind_trial::PROTOTYPE_KIND;
use openbindings::{ConformantDocument, validate_document};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Case {
    pub id: String,
    #[serde(rename = "case")]
    pub title: String,
    pub rules: Vec<String>,
    pub obi: Value,
    #[serde(default = "call_api")]
    pub binding: String,
    pub context: Option<Value>,
    #[serde(default)]
    pub reflection: BTreeMap<String, BTreeMap<String, Value>>,
    #[serde(default)]
    pub host: HostConditions,
    pub steps: Vec<Step>,
    pub expected: Expected,
}

fn call_api() -> String {
    "call.api".into()
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct HostConditions {
    pub certificate: Option<Certificate>,
    pub expected_server_name_indication: Option<String>,
    pub holds_client_certificate: bool,
    pub asks_for_client_certificate: bool,
    pub expected_client_certificate: Option<bool>,
    pub plaintext_connections: Option<usize>,
    pub refuses_connections: bool,
    pub exact_numbers: Option<bool>,
    pub binary32_members: Vec<String>,
    pub response_coding: Option<String>,
    pub offers: Option<Vec<String>>,
    pub max_response_message_bytes: Option<usize>,
    pub service_config_retries: Option<Vec<String>>,
    pub incoming_metadata: Option<Vec<(String, String)>>,
    pub response_received: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Certificate {
    pub names: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Step {
    Input(String),
    Close(bool),
    BreakOff(bool),
    Abandon(bool),
    ElapseMs(u64),
    Hold(bool),
    MayEnd(String),
    Observe(Observe),
    /// The server reads this one, and stops at a member it does not know.
    Server(Value),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Observe {
    pub opened: Option<bool>,
    pub messages: Option<Vec<Message>>,
    pub values_json: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub hex: String,
    /// For a reader.
    pub text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Expected {
    pub outcome: Option<String>,
    pub or_else: Option<String>,
    pub code: Option<String>,
    pub class: Option<String>,
    #[serde(default)]
    pub requires_one_of: Vec<String>,
    pub rpc: Option<Rpc>,
    pub reflection: Option<Asked>,
    pub values_json: Vec<String>,
    #[serde(default)]
    pub values_may_stop: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Rpc {
    pub path: String,
    pub scheme: String,
    pub authority: String,
    pub messages: Vec<Message>,
    pub half_close: bool,
    pub cancelled: Option<bool>,
    #[serde(default)]
    pub metadata: Vec<(String, String)>,
    pub sent_again: Option<Permitted>,
    pub timeout_ms_at_most: Option<u64>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Permitted {
    Permitted,
}

/// Which reflection services were asked, and how.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Asked {
    pub v1: bool,
    pub v1alpha: bool,
    pub scheme: Option<String>,
    pub authority: Option<String>,
    #[serde(default)]
    pub metadata: Vec<(String, String)>,
}

/// What these cases ask of the text itself. Compiled first, it is no longer the question.
const ON_TEXT: [&str; 8] = [
    "G-014", "G-050", "G-051", "G-440", "G-476", "G-479", "G-486", "G-499",
];

/// Cases that this host's evaluator declines, which GRPC-P-12 permits. Such a refusal is a path
/// not exercised and never a pass. It has to be exactly that refusal: any other end fails, a
/// success included, so that an entry goes when the evaluator learns the expression.
const DECLINED: [(&str, &str); 1] = [(
    "G-309",
    "the evaluator does not take the regular expression of its input",
)];

impl Case {
    /// Why the evaluator may decline this case.
    pub fn declined(&self) -> Option<&'static str> {
        let entry = DECLINED.iter().find(|(id, _)| *id == self.id);
        entry.map(|(_, why)| *why)
    }

    /// Why this adapter cannot be put in the position a case describes.
    pub fn not_expressible(&self, as_written: bool) -> Option<&'static str> {
        let host = &self.host;
        if host.exact_numbers == Some(false) {
            Some("it needs an implementation that cannot hold every number exactly")
        } else if host.offers.is_some() || host.response_coding.is_some() {
            Some("it needs an implementation that can remove a compression")
        } else if host.service_config_retries.is_some() {
            Some("it needs an implementation that reads a service configuration")
        } else if host.incoming_metadata.is_some() {
            Some("it needs a host that is itself called through gRPC")
        } else if !as_written && ON_TEXT.contains(&self.id.as_str()) {
            Some("it asks whether .proto text is taken, and the adapter reads none")
        } else {
            None
        }
    }

    fn sources(&self) -> impl Iterator<Item = &Value> {
        let sources = self.obi["sources"].as_object().expect("sources");
        sources.values().map(|source| &source["data"])
    }

    /// The schema a case gives as text, compiled. Read as written, text that protoc does not
    /// take is the case's own business.
    pub fn schema(&self, as_written: bool) -> Result<Option<Vec<u8>>, String> {
        let Some(text) = self.sources().find_map(|data| data["content"].as_str()) else {
            return Ok(None);
        };
        match compile(&BTreeMap::from([("schema.proto", text)])) {
            Ok(set) => Ok(Some(set)),
            Err(_) if as_written => Ok(None),
            Err(why) => Err(format!("protoc does not take its schema: {why}")),
        }
    }

    /// The schema a case carries as an object.
    pub fn carried(&self) -> Option<&Value> {
        self.sources()
            .map(|data| &data["content"])
            .find(|content| content.is_object())
    }

    /// The case's OBI under the experiment's name for the kind, with `descriptors` in place of
    /// the schema's text.
    pub fn document(&self, descriptors: Option<&Value>) -> Result<ConformantDocument, String> {
        let mut obi = self.obi.clone();
        for source in obi["sources"]
            .as_object_mut()
            .expect("sources")
            .values_mut()
        {
            assert_eq!(source["kind"], "openbindings.grpc@1");
            source["kind"] = PROTOTYPE_KIND.into();
            if let (Some(set), Some(content)) = (descriptors, source.pointer_mut("/data/content"))
                && content.is_string()
            {
                *content = set.clone();
            }
        }
        validate_document(obi.to_string().as_bytes())
            .map_err(|error| format!("the SDK does not read the OBI: {error:?}"))?
            .conformant()
            .ok_or_else(|| "the SDK calls the OBI not conformant".into())
    }

    /// Every `host:port` a call of this case could name, in lower case.
    pub fn destinations(&self) -> Vec<String> {
        let mut named: Vec<&str> = self
            .sources()
            .filter_map(|data| data["location"].as_str())
            .collect();
        if let Some(context) = &self.context {
            named.extend(context["server"]["baseUrl"].as_str());
            if let Some(credentials) = context["credentials"].as_object() {
                named.extend(credentials.keys().map(String::as_str));
            }
        }
        let mut all: Vec<String> = named.into_iter().filter_map(destination).collect();
        all.sort();
        all.dedup();
        all
    }

    /// The metadata that context supplies for a call to `scheme` and `authority`: what is
    /// under `metadata`, and the credentials of that destination alone.
    pub fn supplied(&self, scheme: &str, authority: &str) -> Vec<(String, String)> {
        let Some(context) = &self.context else {
            return Vec::new();
        };
        let scheme = if scheme == "https" { "grpcs" } else { "grpc" };
        let here = format!("{scheme}://{authority}");
        let held = context["credentials"].as_object();
        let held = held.into_iter().flatten();
        held.filter(|(to, _)| to.eq_ignore_ascii_case(&here))
            .map(|(_, entries)| entries)
            .chain([&context["metadata"]])
            .filter_map(Value::as_object)
            .flatten()
            .flat_map(|(name, value)| {
                let values = value
                    .as_array()
                    .map_or(std::slice::from_ref(value), |all| all);
                let text = values.iter().filter_map(Value::as_str);
                text.map(|text| (name.to_lowercase(), text.to_owned()))
            })
            .collect()
    }
}

fn destination(named: &str) -> Option<String> {
    let address = named.split_once("://").map_or(named, |(_, rest)| rest);
    let (host, port) = address.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    let bare = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'));
    let plain = |c: char| c.is_ascii_alphanumeric() || "-._".contains(c);
    let sound = bare.is_some() || !host.is_empty() && host.chars().all(plain);
    (sound && port > 0).then(|| address.to_lowercase())
}

/// The octets of a descriptor set, or why there is none.
type Compiled = Result<Vec<u8>, String>;

/// protoc's descriptor set, with imports, of files by name.
pub fn compile(files: &BTreeMap<&str, &str>) -> Compiled {
    static MADE: OnceLock<Mutex<HashMap<String, Compiled>>> = OnceLock::new();
    static FOLDERS: AtomicUsize = AtomicUsize::new(0);
    let known = format!("{files:?}");
    let made = MADE.get_or_init(Mutex::default);
    if let Some(set) = made.lock().expect("sets").get(&known) {
        return set.clone();
    }
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "cases-{}-{}",
        std::process::id(),
        FOLDERS.fetch_add(1, Ordering::Relaxed)
    ));
    for (name, text) in files {
        let path = folder.join("in").join(name);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("a folder");
        std::fs::write(path, text).expect("a file");
    }
    let set = folder.join("set");
    let ran = Command::new("protoc")
        .current_dir(folder.join("in"))
        // Without the options that only the source needs, protoc may refuse its own set.
        .args(["-I", ".", "--include_imports", "--retain_options"])
        .arg("--descriptor_set_out")
        .arg(&set)
        .args(files.keys())
        .output()
        .expect("the cases need protoc on the path");
    let result = if ran.status.success() {
        Ok(std::fs::read(&set).expect("the set"))
    } else {
        Err(String::from_utf8_lossy(&ran.stderr).trim().to_owned())
    };
    std::fs::remove_dir_all(&folder).expect("the folder is this run's own");
    let mut made = made.lock().expect("sets");
    made.insert(known, result.clone());
    result
}
