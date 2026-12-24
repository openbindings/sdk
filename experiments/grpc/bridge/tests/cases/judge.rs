//! Compares what was seen with what a case expects, as `kind/format.json` says.
use grpc_kind_trial::{EvaluationError, ReflectionFailure, Refusal, ResolveError};
use grpc_sdk_bridge_trial::AdapterOutcome;
use openbindings::{JsonKind, JsonRef, JsonValue};
use openbindings_invocation::InvocationError;
use serde_json::Value;

use crate::{
    case::{Case, Message, Rpc},
    server::Server,
};

/// The caller's side of a call.
pub struct Seen<'a> {
    pub end: Option<Result<(), InvocationError>>,
    pub diagnostic: Option<AdapterOutcome>,
    pub values: Vec<JsonValue>,
    /// The outcome with which the case lets the call end before its last steps.
    pub early: Option<&'a str>,
}

/// The names the protocol itself puts among a request's headers.
const PROTOCOL: [&str; 5] = [
    "te",
    "content-type",
    "user-agent",
    "grpc-timeout",
    "grpc-accept-encoding",
];

pub async fn judge(case: &Case, seen: &Seen<'_>, server: &mut Server) -> Vec<String> {
    if case.declined().is_some() {
        return declined(seen, server);
    }
    let expected = &case.expected;
    let mut wrong = Vec::new();
    outcome(case, seen, &mut wrong);
    let may_stop = expected.values_may_stop || seen.early.is_some();
    wrong.extend(values(case, &expected.values_json, &seen.values, may_stop));

    let opened = server.rpcs().len();
    match &expected.rpc {
        None if opened > 0 => wrong.push("the bound RPC was opened".into()),
        None => {}
        Some(_) if opened == 0 => wrong.push("the bound RPC was not opened".into()),
        Some(rpc) => {
            let most = 1 + usize::from(rpc.sent_again.is_some());
            if opened > most {
                wrong.push(format!("{opened} bound RPCs, where {most} may be seen"));
            }
            for open in server.rpcs() {
                head(
                    case,
                    open.head,
                    &rpc.scheme,
                    &rpc.authority,
                    &rpc.metadata,
                    &mut wrong,
                );
                if open.head["path"] != rpc.path {
                    wrong.push(format!("path {}", open.head["path"]));
                }
                timeout(rpc, open.head, &mut wrong);
                if open.rest > 0 {
                    wrong.push("the request ends within a message".into());
                }
            }
            let rpcs = server.rpcs();
            let last = rpcs.last().expect("at least one");
            if seen.early.is_none() && last.half_closed != rpc.half_close {
                wrong.push(format!("half-closed: {}", last.half_closed));
            }
            if let Some(cancelled) = rpc.cancelled
                && (last.reset == Some("CANCEL")) != cancelled
            {
                wrong.push(format!("cancelled: {:?}", last.reset));
            }
            let partial = seen.early.is_some();
            wrong.extend(messages(server, &rpc.path, &rpc.messages, partial).await);
        }
    }
    reflection(case, server, &mut wrong);
    connections(case, server, &mut wrong);
    wrong
}

/// What was not a refusal for want of the evaluator, before any connection.
fn declined(seen: &Seen<'_>, server: &Server) -> Vec<String> {
    let mut wrong = Vec::new();
    let refused = matches!(&seen.end, Some(Err(error)) if error.code() == "ERR_REFUSED");
    let unsupported = matches!(
        &seen.diagnostic,
        Some(AdapterOutcome::Refused(Refusal::Expression {
            why: EvaluationError::Unsupported,
            ..
        }))
    );
    if !refused || !unsupported || !seen.values.is_empty() {
        wrong.push("the evaluator no longer declines it: take it from DECLINED".into());
    }
    if server.events("conn").count() > 0 {
        wrong.push("a connection was made".into());
    }
    wrong
}

fn outcome(case: &Case, seen: &Seen<'_>, wrong: &mut Vec<String>) {
    let expected = &case.expected;
    let (Some(wanted), Some(end)) = (&expected.outcome, &seen.end) else {
        return; // none is stated, or that the call did not end is already said
    };
    let code = end.as_ref().err().map(InvocationError::code);
    let name = match code {
        None => "success",
        Some("CONTEXT_REQUIRED") => "contextRequired",
        Some("ERR_REFUSED") => "refused",
        Some("ERR_EXECUTION_FAILED") => "exchangeFailure",
        Some("ERR_CANCELLED") => "cancelled",
        Some(code) if code.starts_with("openbindings.grpc.") => "unsuccessful",
        Some(other) => other,
    };
    if seen.early.is_some() {
        if seen.early != Some(name) {
            wrong.push(format!("outcome {name}, where {:?} may end it", seen.early));
        }
        return;
    }
    if name != wanted && Some(name) != expected.or_else.as_deref() {
        wrong.push(format!("outcome {name}, expected {wanted}"));
    }
    if let Some(wanted) = &expected.code
        && code != Some(wanted)
    {
        wrong.push(format!("code {code:?}, expected {wanted}"));
    }
    if name == "refused" {
        // Such a refusal can be this runner's own doing, so it never passes for the case's.
        if let Some(
            AdapterOutcome::Refused(why) | AdapterOutcome::Unresolved(ResolveError::Refused(why)),
        ) = &seen.diagnostic
            && matches!(
                why,
                Refusal::DestinationNotAuthorized(_) | Refusal::DestinationMismatch { .. }
            )
        {
            wrong.push("refused for a destination that this runner does not serve".into());
        }
        match (&expected.class, &seen.diagnostic) {
            (Some(wanted), Some(told)) if !classes(told).contains(&wanted.as_str()) => {
                wrong.push(format!(
                    "refusal class {:?} as this runner reads it, expected {wanted}",
                    classes(told)
                ));
            }
            // Then there is nothing to compare, which the log has to show.
            (Some(wanted), None) => {
                println!(
                    "  {}: no account of the refusal, expected {wanted}",
                    case.id
                );
            }
            _ => {}
        }
    }
    if let Some(Err(error)) = &seen.end
        && !expected.requires_one_of.is_empty()
    {
        let asked = error.context_required().map(|asks| {
            let mut asked = Vec::new();
            let schema: Value = serde_json::from_str(&asks.schema().to_json()).expect("JSON");
            required(&schema, "", &mut asked);
            asked
        });
        for member in &expected.requires_one_of {
            if !asked.as_ref().is_some_and(|asked| asked.contains(member)) {
                wrong.push(format!("the challenge does not offer {member}: {asked:?}"));
            }
        }
    }
}

/// The members, as dotted paths, that a schema or one of its alternatives requires.
fn required(schema: &Value, under: &str, found: &mut Vec<String>) {
    for name in schema["required"].as_array().into_iter().flatten() {
        let name = name.as_str().expect("a name");
        let path = format!("{under}{name}");
        required(&schema["properties"][name], &format!("{path}."), found);
        found.push(path);
    }
    for choice in schema["anyOf"].as_array().into_iter().flatten() {
        required(choice, under, found);
    }
}

/// The refusal classes of the kind's section 12 that the adapter's own account can mean. The
/// adapter reports no class, so this reading is the runner's. Empty where none fits.
fn classes(told: &AdapterOutcome) -> &'static [&'static str] {
    match told {
        AdapterOutcome::Context(_) => &["cannotBeSent"],
        AdapterOutcome::Unresolved(why) => match why {
            ResolveError::SourceData(_)
            | ResolveError::Location(_)
            | ResolveError::Descriptor(_)
            | ResolveError::BindingData(_)
            | ResolveError::Selector(_) => &["notValid"],
            ResolveError::NotCovered(_) => &["notSupported"],
            ResolveError::UnknownSelector(_) | ResolveError::Slot(_) => &["unusable"],
            // It covers both what is defective and what the kind leaves out.
            ResolveError::SchemaRange(_) => &["unusable", "excluded"],
            ResolveError::Reflection(ReflectionFailure::DeadlineElapsed) => &["cannotBeSent"],
            ResolveError::Reflection(_) => &["unusable"],
            ResolveError::Refused(why) => refusal(why),
            _ => &[],
        },
        AdapterOutcome::Refused(why) => refusal(why),
        AdapterOutcome::Failed(grpc_kind_trial::Failure::Refused(why)) => refusal(why),
        AdapterOutcome::Failed(_) => &[],
    }
}

fn refusal(why: &Refusal) -> &'static [&'static str] {
    match why {
        Refusal::TransportElectionRequired
        | Refusal::TransportConflict
        | Refusal::Input(_)
        | Refusal::InputBound(_)
        | Refusal::InputLookup(_)
        | Refusal::DeadlineElapsed => &["cannotBeSent"],
        Refusal::Expression {
            why: EvaluationError::Syntax,
            ..
        } => &["notValid"],
        Refusal::Expression { .. } | Refusal::NoEvaluator => &["notSupported"],
        _ => &[],
    }
}

/// What differs between the output values and those expected.
pub fn values(
    case: &Case,
    expected: &[String],
    given: &[JsonValue],
    may_stop: bool,
) -> Option<String> {
    let wanted: Vec<JsonValue> = expected
        .iter()
        .map(|text| JsonValue::parse(text.as_str()).expect("an expected value is JSON"))
        .collect();
    let binary32 = &case.host.binary32_members;
    let enough = given.len() == wanted.len() || may_stop && given.len() < wanted.len();
    let same = |(a, b): (&JsonValue, &JsonValue)| equal(a.view(), b.view(), None, binary32);
    if enough && wanted.iter().zip(given).all(same) {
        return None;
    }
    let given: Vec<_> = given.iter().map(JsonValue::text).collect();
    Some(format!("values {given:?}, expected {expected:?}"))
}

/// JSON equality with exact numbers, but for those of a member named in `binary32`.
fn equal(a: JsonRef<'_>, b: JsonRef<'_>, member: Option<&str>, binary32: &[String]) -> bool {
    if a.kind() != b.kind() {
        return false;
    }
    match a.kind() {
        JsonKind::Object => {
            let (a, b): (Vec<_>, Vec<_>) = (
                a.members().expect("an object").collect(),
                b.members().expect("an object").collect(),
            );
            a.len() == b.len()
                && a.iter().all(|one| {
                    let same = |other: &&_| same_name(one, other);
                    let mut found = b.iter().filter(same);
                    let name = one.name.as_str();
                    found.next().is_some_and(|other| {
                        equal(one.value, other.value, name.as_deref(), binary32)
                    }) && found.next().is_none()
                })
        }
        JsonKind::Array => {
            let (a, b): (Vec<_>, Vec<_>) = (
                a.elements().expect("an array").collect(),
                b.elements().expect("an array").collect(),
            );
            a.len() == b.len()
                && a.iter()
                    .zip(&b)
                    .all(|(a, b)| equal(*a, *b, member, binary32))
        }
        JsonKind::Number if member.is_some_and(|name| binary32.iter().any(|it| it == name)) => {
            let round = |number: JsonRef<'_>| number.text().parse::<f32>().expect("a number");
            round(a) == round(b)
        }
        _ => a.to_owned().semantic_eq(&b.to_owned()) == Some(true),
    }
}

fn same_name(a: &openbindings::JsonMember<'_>, b: &openbindings::JsonMember<'_>) -> bool {
    a.name.to_owned().semantic_eq(&b.name.to_owned()) == Some(true)
}

/// What differs between the messages of the bound RPCs and those expected, in order.
pub async fn messages(
    server: &mut Server,
    path: &str,
    expected: &[Message],
    partial: bool,
) -> Vec<String> {
    let mut wrong = Vec::new();
    let all: Vec<Vec<(String, u64)>> = server
        .rpcs()
        .iter()
        .map(|rpc| {
            let one = |it: &&Value| {
                let hex = it["hex"].as_str().expect("hexadecimal").to_owned();
                (hex, it["flag"].as_u64().expect("a flag"))
            };
            rpc.messages.iter().map(one).collect()
        })
        .collect();
    let last = all.len().saturating_sub(1);
    for (at, got) in all.iter().enumerate() {
        // An RPC that was sent again may have broken off at any message.
        let partial = partial || at < last;
        if got.len() > expected.len() || got.len() < expected.len() && !partial {
            wrong.push(format!(
                "{} messages, expected {}",
                got.len(),
                expected.len()
            ));
        }
        for ((hex, flag), wanted) in got.iter().zip(expected) {
            if *flag != 0 {
                wrong.push(format!("a message with the flag {flag}"));
            }
            if *hex != wanted.hex {
                let (same, detail) = server.same(path, hex, &wanted.hex).await;
                if !same {
                    let (hex, wanted, text) = (hex, &wanted.hex, &wanted.text);
                    wrong.push(format!(
                        "message {hex}, expected {wanted} ({text}): {detail}"
                    ));
                }
            }
        }
    }
    wrong
}

/// Where a call went and what went with it.
fn head(
    case: &Case,
    head: &Value,
    scheme: &str,
    authority: &str,
    metadata: &[(String, String)],
    wrong: &mut Vec<String>,
) {
    let text = |member: &str| head[member].as_str().unwrap_or_default();
    if text("method") != "POST" {
        wrong.push(format!("method {}", head["method"]));
    }
    if text("scheme") != scheme || head["tls"] != (scheme == "https") {
        wrong.push(format!(
            "scheme {} with TLS {}",
            head["scheme"], head["tls"]
        ));
    }
    if !text("authority").eq_ignore_ascii_case(authority) {
        wrong.push(format!(
            "authority {}, expected {authority}",
            head["authority"]
        ));
    }
    if !text("destination").eq_ignore_ascii_case(authority) {
        wrong.push(format!(
            "it went to {}, not {authority}",
            head["destination"]
        ));
    }
    let sent: Vec<(String, String)> = head["metadata"]
        .as_array()
        .expect("pairs")
        .iter()
        .map(|pair| {
            let name = pair[0].as_str().expect("a name").to_owned();
            let value = octets(pair[1].as_str().expect("hexadecimal"));
            (name, String::from_utf8_lossy(&value).into_owned())
        })
        .collect();
    let plain = |(name, value): &(String, String)| {
        let binary = name.ends_with("-bin");
        let value = if binary {
            value.trim_end_matches('=')
        } else {
            value
        };
        (name.to_lowercase(), value.to_owned())
    };
    let sent: Vec<_> = sent.iter().map(plain).collect();
    let mut left = sent.clone();
    let mut at = 0;
    for pair in metadata.iter().map(plain) {
        match sent[at..].iter().position(|it| *it == pair) {
            // The values of one name keep their order.
            Some(found) if metadata.iter().filter(|it| it.0 == pair.0).count() > 1 => {
                at += found + 1;
            }
            Some(_) => {}
            None if sent.contains(&pair) => wrong.push(format!("{pair:?} out of order")),
            None => wrong.push(format!("metadata {pair:?} is missing")),
        }
        if let Some(found) = left.iter().position(|it| *it == pair) {
            left.remove(found);
        }
    }
    for pair in case.supplied(scheme, authority).iter().map(plain) {
        if let Some(found) = left.iter().position(|it| *it == pair) {
            left.remove(found);
        }
    }
    left.retain(|(name, _)| !PROTOCOL.contains(&name.as_str()));
    if !left.is_empty() {
        wrong.push(format!(
            "metadata nobody supplied for {authority}: {left:?}"
        ));
    }
}

fn octets(hex: &str) -> Vec<u8> {
    (0..hex.len() / 2)
        .map(|at| u8::from_str_radix(&hex[2 * at..2 * at + 2], 16).expect("hexadecimal"))
        .collect()
}

fn timeout(rpc: &Rpc, head: &Value, wrong: &mut Vec<String>) {
    let Some(most) = rpc.timeout_ms_at_most else {
        return;
    };
    let pairs = head["metadata"].as_array().expect("pairs");
    let sent = pairs.iter().find(|pair| pair[0] == "grpc-timeout");
    let text = sent.map(|pair| String::from_utf8(octets(pair[1].as_str().expect("hex"))));
    let text = text.and_then(Result::ok).unwrap_or_default();
    let nanoseconds = text.split_at_checked(text.len().saturating_sub(1));
    let nanoseconds = nanoseconds.and_then(|(count, unit)| {
        let count: u128 = count.parse().ok()?;
        let unit: u128 = match unit {
            "H" => 3_600_000_000_000,
            "M" => 60_000_000_000,
            "S" => 1_000_000_000,
            "m" => 1_000_000,
            "u" => 1_000,
            "n" => 1,
            _ => return None,
        };
        Some(count * unit)
    });
    if nanoseconds.is_none_or(|it| it > u128::from(most) * 1_000_000) {
        wrong.push(format!("grpc-timeout {text:?}, expected at most {most} ms"));
    }
}

fn reflection(case: &Case, server: &Server, wrong: &mut Vec<String>) {
    let asked = |version: &str| {
        server
            .events("reflection")
            .any(|it| it["version"] == version)
    };
    let (v1, v1alpha) = (asked("v1"), asked("v1alpha"));
    let expected = case.expected.reflection.as_ref();
    let wanted = expected.map_or((false, false), |it| (it.v1, it.v1alpha));
    if (v1, v1alpha) != wanted {
        wrong.push(format!(
            "reflection asked (v1, v1alpha): {:?}, expected {wanted:?}",
            (v1, v1alpha)
        ));
    }
    if let Some(expected) = expected
        && let (Some(scheme), Some(authority)) = (&expected.scheme, &expected.authority)
    {
        for it in server.events("reflection") {
            let mut found = Vec::new();
            head(case, it, scheme, authority, &expected.metadata, &mut found);
            wrong.extend(found.into_iter().map(|what| format!("reflection: {what}")));
        }
    }
}

/// The connections, and with them the rule that a supplied address changes nothing but where
/// the bytes go: TLS asks for the name the case has.
fn connections(case: &Case, server: &Server, wrong: &mut Vec<String>) {
    let host = &case.host;
    for it in server.events("conn") {
        let destination = it["destination"].as_str().expect("a destination");
        let (name, _) = destination.rsplit_once(':').expect("host:port");
        let named = host.expected_server_name_indication.as_deref();
        // An address is never sent as a server name (RFC 6066 section 3).
        let address = name.starts_with('[') || name.parse::<std::net::Ipv4Addr>().is_ok();
        let wanted = named.unwrap_or(if address { "" } else { name });
        if it["tls"] == true && it["serverName"] != wanted {
            wrong.push(format!(
                "TLS asks for {}, expected {wanted:?}",
                it["serverName"]
            ));
        }
        let presented = it["clientCertificate"] == true;
        if host
            .expected_client_certificate
            .is_some_and(|want| want != presented)
        {
            wrong.push(format!("client certificate presented: {presented}"));
        }
    }
    let plaintext = server
        .events("conn")
        .filter(|it| it["tls"] == false)
        .count();
    if host
        .plaintext_connections
        .is_some_and(|most| plaintext > most)
    {
        wrong.push(format!("{plaintext} connections without TLS"));
    }
}
