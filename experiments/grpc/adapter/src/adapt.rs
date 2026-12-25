//! A binding's `input` and `output`: how the operation's values correspond to the request
//! and response values of `protojson.rs` (the kind's sections 9.7 and 9.8).
//!
//! Each applies to one value by itself, so a stream stays a stream. A member map is this
//! module's own. An expression is evaluated by the host's [`Evaluator`]: this crate names
//! no JSONata library. What stopped one is said by member and cause, never with the
//! expression or a value.
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::Arc,
};

use base64::{
    Engine as _, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use openbindings::{JsonKind, JsonMember, JsonRef, JsonValue};
use prost_reflect::MessageDescriptor;
use tonic::codegen::http::{HeaderMap, HeaderName, HeaderValue};

use crate::{
    editions,
    error::{Refusal, ResolveError, ValueError},
    host::{self, Grant},
    lookup::Need,
};

/// Base64 with padding (RFC 4648 §4), read without it too, as gRPC sends it.
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// The types that ProtoJSON does not write as an object of their own fields. The slots of
/// a member map for one of them are no field names (GRPC-P-69).
const NOT_ITS_FIELDS: [&str; 16] = [
    "google.protobuf.Any",
    "google.protobuf.Duration",
    "google.protobuf.FieldMask",
    "google.protobuf.ListValue",
    "google.protobuf.Struct",
    "google.protobuf.Timestamp",
    "google.protobuf.Value",
    "google.protobuf.BoolValue",
    "google.protobuf.BytesValue",
    "google.protobuf.DoubleValue",
    "google.protobuf.FloatValue",
    "google.protobuf.Int32Value",
    "google.protobuf.Int64Value",
    "google.protobuf.StringValue",
    "google.protobuf.UInt32Value",
    "google.protobuf.UInt64Value",
];

/// Evaluates a binding's JSONata expressions, as section 9.8 of the kind says. The host
/// supplies it with [`Grant::with_evaluator`].
///
/// The expressions come from a document somebody else wrote, and [`Self::evaluate`] holds
/// its thread until it returns. So an evaluator keeps bounds of its own on time and memory
/// and gives [`EvaluationError::Limit`] at them. It never gives a result that differs from
/// the one the kind states (GRPC-P-72).
pub trait Evaluator: Send + Sync {
    /// Whether `expression` is a JSONata expression. Nothing is evaluated.
    fn check(&self, expression: &str) -> Result<(), EvaluationError>;

    /// The result of `expression` over `value`, which it sees as `$`, undefined where there
    /// is none. With `metadata` it also sees that as `$metadata`, and nothing else ever
    /// (GRPC-P-73). `Ok(None)` is an undefined result. A result that is no JSON value has
    /// failed (GRPC-P-72).
    fn evaluate(
        &self,
        expression: &str,
        value: Option<&JsonValue>,
        metadata: Option<&JsonValue>,
    ) -> Result<Option<JsonValue>, EvaluationError>;
}

/// Why an expression gives no result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EvaluationError {
    /// The text is not a JSONata expression, so the binding data is not valid (GRPC-D-05).
    Syntax,
    /// The evaluation raised an error, or its result is no JSON value.
    Failed,
    /// It reached a bound the evaluator keeps.
    Limit,
    /// The evaluator cannot give the result the kind states.
    Unsupported,
}

impl fmt::Display for EvaluationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Syntax => "is not a JSONata expression",
            Self::Failed => "failed",
            Self::Limit => "reached a limit of this host's evaluator",
            Self::Unsupported => "is not supported by this host's evaluator",
        })
    }
}
impl std::error::Error for EvaluationError {}

impl Grant {
    /// Evaluate the expressions of bindings with `evaluator`. Without one, a binding that
    /// has an expression is refused before anything is dialed.
    #[must_use]
    pub fn with_evaluator(mut self, evaluator: Arc<dyn Evaluator>) -> Self {
        self.evaluator = Some(evaluator);
        self
    }
}

/// `input` and `output` as the binding data states them.
#[derive(Clone, Debug, Default)]
pub(crate) struct Adaptation {
    input: Option<Arc<Input>>,
    output: Option<Arc<str>>,
}

#[derive(Debug)]
enum Input {
    Map(BTreeMap<String, Slot>),
    Expression(String),
}

/// What supplies one member of the request value (GRPC-P-68).
#[derive(Debug)]
enum Slot {
    /// The input member of this name.
    Member(String),
    Const(JsonValue),
    /// `"*"`: every input member no other slot names.
    Rest,
}

/// The selector and the adaptation that binding data holds (GRPC-D-05). Whether a text is
/// an expression only [`Adaptation::ready`] can tell.
pub(crate) fn read(data: Option<JsonValue>) -> Result<(String, Adaptation), ResolveError> {
    let invalid = |why: &str| ResolveError::BindingData(why.into());
    let data = data.ok_or_else(|| invalid("data is required; it carries the selector"))?;
    let members = (data.view().members()).ok_or_else(|| invalid("data must be an object"))?;
    let mut selector = None;
    let mut adaptation = Adaptation::default();
    for JsonMember { name, value } in members {
        let text = value.as_str().map(Cow::into_owned);
        match name.as_str().as_deref() {
            Some("selector") => {
                selector = Some(text.ok_or_else(|| invalid("selector must be a string"))?);
            }
            Some("input") => {
                let input = match text {
                    Some(text) => Input::Expression(text),
                    None => Input::Map(slots(value)?),
                };
                adaptation.input = Some(Arc::new(input));
            }
            Some("output") => {
                let text = text.ok_or_else(|| invalid("output must be a string"))?;
                adaptation.output = Some(text.into());
            }
            Some(name) if name.starts_with("x-") => {}
            _ => {
                let why = format!("member {} is not defined by this reading", name.text());
                return Err(ResolveError::BindingData(why));
            }
        }
    }
    let selector = selector.ok_or_else(|| invalid("selector is required"))?;
    Ok((selector, adaptation))
}

fn slots(map: JsonRef<'_>) -> Result<BTreeMap<String, Slot>, ResolveError> {
    let invalid = |why: &str| ResolveError::BindingData(why.into());
    let members = (map.members()).ok_or_else(|| invalid("input must be a string or an object"))?;
    let mut slots = BTreeMap::new();
    let mut rest = false;
    for JsonMember { name, value } in members {
        let slot = if value.kind() == JsonKind::String {
            let text = (value.as_str())
                .ok_or_else(|| invalid("a slot of input names a member with no Unicode text"))?;
            match &*text {
                "*" if rest => return Err(invalid("two slots of input are \"*\"")),
                "*" => {
                    rest = true;
                    Slot::Rest
                }
                _ => Slot::Member(text.into_owned()),
            }
        } else {
            let mut only = value.members().into_iter().flatten();
            match (only.next(), only.next()) {
                (Some(member), None) if member.name.as_str().as_deref() == Some("const") => {
                    Slot::Const(member.value.to_owned())
                }
                _ => {
                    return Err(invalid(
                        "a slot of input must be a string or {\"const\": ...}",
                    ));
                }
            }
        };
        let name = (name.as_str())
            .ok_or_else(|| invalid("the name of a slot of input has no Unicode text"))?;
        slots.insert(name.into_owned(), slot);
    }
    Ok(slots)
}

/// The full name in `[full.name]`, by which a member sets an extension.
fn extension(slot: &str) -> Option<&str> {
    slot.strip_prefix('[')?.strip_suffix(']')
}

/// The field or extension of `request` that a member called `slot` sets (GRPC-P-63).
fn number(request: &MessageDescriptor, slot: &str) -> Result<u32, String> {
    let mut named = (request.fields()).filter(|field| editions::json_name(field).0 == slot);
    match (named.next(), named.next()) {
        (Some(_), Some(_)) => return Err(format!("the slot {slot:?} of input fits two fields")),
        (Some(field), None) => return Ok(field.number()),
        _ => {}
    }
    (request.get_field_by_name(slot).map(|field| field.number()))
        .or_else(|| {
            Some(
                request
                    .get_extension_by_full_name(extension(slot)?)?
                    .number(),
            )
        })
        .ok_or_else(|| {
            let request = request.full_name();
            format!("the slot {slot:?} of input names no field of {request}")
        })
}

impl Adaptation {
    fn map(&self) -> Option<&BTreeMap<String, Slot>> {
        match self.input.as_deref()? {
            Input::Map(slots) => Some(slots),
            Input::Expression(_) => None,
        }
    }

    /// Extensions the member map names and the schema of `request` lacks. A reflected
    /// schema is completed with them before the map is judged (GRPC-P-17).
    pub(crate) fn needs(&self, request: &MessageDescriptor) -> BTreeSet<Need> {
        if request.extension_ranges().len() == 0 {
            return BTreeSet::new();
        }
        (self.map().into_iter().flat_map(BTreeMap::keys))
            .filter_map(|slot| extension(slot))
            .filter(|name| request.get_extension_by_full_name(name).is_none())
            .map(|name| Need::Symbol(name.to_owned()))
            .collect()
    }

    /// Whether every slot of the member map names a field of its own (GRPC-P-69).
    pub(crate) fn fits(&self, request: &MessageDescriptor) -> Result<(), ResolveError> {
        let Some(slots) = self.map() else {
            return Ok(());
        };
        if NOT_ITS_FIELDS.contains(&request.full_name()) {
            return Ok(());
        }
        let mut taken = BTreeSet::new();
        for slot in slots.keys() {
            if !taken.insert(number(request, slot).map_err(ResolveError::Slot)?) {
                let why = format!("the slot {slot:?} of input names a field another slot names");
                return Err(ResolveError::Slot(why));
            }
        }
        Ok(())
    }

    /// The adaptation with `grant`'s evaluator, once that has found its texts to be
    /// expressions.
    pub(crate) fn ready(&self, grant: &Grant) -> Result<Adapter, Refusal> {
        let input = match self.input.as_deref() {
            Some(Input::Expression(text)) => Some(&**text),
            _ => None,
        };
        for (member, text) in [("input", input), ("output", self.output.as_deref())] {
            let Some(text) = text else { continue };
            let evaluator = grant.evaluator.as_ref().ok_or(Refusal::NoEvaluator)?;
            (evaluator.check(text)).map_err(|why| Refusal::Expression { member, why })?;
        }
        Ok(Adapter {
            stated: self.clone(),
            evaluator: grant.evaluator.clone(),
            metadata: None,
        })
    }
}

/// The adaptation of one call.
#[derive(Clone)]
#[cfg_attr(test, derive(Default))]
pub(crate) struct Adapter {
    stated: Adaptation,
    evaluator: Option<Arc<dyn Evaluator>>,
    /// `$metadata`, once the response's headers are here.
    metadata: Option<JsonValue>,
}

impl Adapter {
    /// The request value for one input value, or for none. `None` is the message with no
    /// field set (GRPC-P-67).
    pub(crate) fn input<'v>(
        &self,
        value: Option<&'v JsonValue>,
    ) -> Result<Option<Cow<'v, JsonValue>>, ValueError> {
        let Some(input) = self.stated.input.as_deref() else {
            return Ok(value.map(Cow::Borrowed));
        };
        if value.is_some_and(JsonValue::has_duplicate_names) {
            return Err(ValueError::new("an object repeats a member name"));
        }
        match input {
            Input::Map(slots) => mapped(slots, value).map(Some),
            Input::Expression(text) => self.evaluate("input", text, value, None),
        }
        .map(|value| value.map(Cow::Owned))
    }

    /// Whether [`Self::output`] evaluates, which holds the thread.
    pub(crate) fn has_output(&self) -> bool {
        self.stated.output.is_some()
    }

    /// Takes the response's headers, for `$metadata`.
    pub(crate) fn headers(&mut self, headers: &HeaderMap) {
        if self.has_output() {
            self.metadata = Some(metadata(headers));
        }
    }

    /// The output value for one response value. `None` gives none for it (GRPC-P-70).
    pub(crate) fn output(&self, value: JsonValue) -> Result<Option<JsonValue>, ValueError> {
        match &self.stated.output {
            None => Ok(Some(value)),
            Some(text) => self.evaluate("output", text, Some(&value), self.metadata.as_ref()),
        }
    }

    fn evaluate(
        &self,
        member: &str,
        text: &str,
        value: Option<&JsonValue>,
        metadata: Option<&JsonValue>,
    ) -> Result<Option<JsonValue>, ValueError> {
        // `ready` found one, or there is no expression.
        (self.evaluator.as_ref())
            .ok_or(EvaluationError::Unsupported)
            .and_then(|evaluator| evaluator.evaluate(text, value, metadata))
            .map_err(|why| {
                let message = format!("the binding's {member} expression {why}");
                ValueError::evaluation(message, why)
            })
    }
}

/// The object a member map gives (GRPC-P-68). Values are copied as they are, so a number
/// keeps its exact value.
fn mapped(
    slots: &BTreeMap<String, Slot>,
    value: Option<&JsonValue>,
) -> Result<JsonValue, ValueError> {
    let mut members = BTreeMap::new();
    let mut unnamed = false;
    if let Some(value) = value {
        let given = (value.view().members())
            .ok_or_else(|| ValueError::new("the binding's input maps members of an object"))?;
        for JsonMember { name, value } in given {
            match name.as_str() {
                Some(name) => _ = members.insert(name, value),
                None => unnamed = true,
            }
        }
    }
    let mut object = BTreeMap::new();
    for (name, slot) in slots {
        let supplied = match slot {
            Slot::Const(value) => Some(value.clone()),
            Slot::Member(from) => members.get(from.as_str()).map(|value| (*value).to_owned()),
            Slot::Rest if value.is_none() => None,
            Slot::Rest if unnamed => {
                return Err(ValueError::new("a member name holds an unpaired surrogate"));
            }
            Slot::Rest => {
                let mut rest = members.clone();
                for slot in slots.values() {
                    if let Slot::Member(taken) = slot {
                        rest.remove(taken.as_str());
                    }
                }
                let rest: BTreeMap<_, _> = (rest.into_iter())
                    .map(|(name, value)| (name, value.to_owned()))
                    .collect();
                Some(json(&rest)?)
            }
        };
        object.extend(supplied.map(|supplied| (name, supplied)));
    }
    json(&object)
}

fn json(value: &impl serde::Serialize) -> Result<JsonValue, ValueError> {
    JsonValue::from_native(value)
        .map_err(|error| ValueError::new(format!("the binding's input gives no value: {error}")))
}

/// `$metadata`: the custom metadata in the response's headers (GRPC-P-71). A name with a
/// value that gRPC does not allow is left out whole.
fn metadata(headers: &HeaderMap) -> JsonValue {
    let entries: BTreeMap<&str, String> = (headers.keys())
        .filter(|name| host::check_key(name.as_str(), is_binary(name)).is_ok())
        .filter_map(|name| {
            let values: Option<Vec<_>> = (headers.get_all(name).iter())
                .map(|value| shown(value, is_binary(name)))
                .collect();
            Some((name.as_str(), values?.join(",")))
        })
        .collect();
    JsonValue::from_native(&entries).expect("an object of strings, bounded by HTTP/2's headers")
}

fn is_binary(name: &HeaderName) -> bool {
    name.as_str().ends_with("-bin")
}

fn shown(value: &HeaderValue, binary: bool) -> Option<String> {
    let printable = value.as_bytes().iter().all(|b| (0x20..=0x7e).contains(b));
    let text = str::from_utf8(value.as_bytes())
        .ok()
        .filter(|_| printable)?;
    if !binary {
        return Some(text.trim_matches(' ').to_owned());
    }
    // An intermediary may have joined several, each with or without padding.
    let values: Option<Vec<_>> = (text.split(','))
        .map(|value| BASE64.decode(value.trim_matches(' ')).ok())
        .map(|octets| octets.map(|octets| BASE64.encode(octets)))
        .collect();
    values.map(|values| values.join(","))
}
