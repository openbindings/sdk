//! Where the end of an RPC came from (GRPC-P-06, §9.4): the server's own `grpc-status`,
//! or this side's reading of something else. Each row scripts one HTTP/2 answer, given
//! to the bound call and to Server Reflection alike. Only what the server sent is a
//! status, only `UNIMPLEMENTED` or HTTP 404 from it selects `v1alpha`, and a single
//! response is delivered only with the server's `OK`. `G-` numbers are the kind's
//! conformance cases. Loopback 127.0.0.1 only.
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use grpc_kind_trial::{
    Code, Event, Failure, Grant, GrpcBinding, Interaction, LocalFailure, NoStatus,
    ReflectionFailure, ReflectionVersion, ResolveError,
};
use h2::Reason;
use openbindings::{ConformantDocument, JsonValue, validate_document};
use prost::bytes::Bytes;
use tokio::{net::TcpListener, time::timeout};
use tonic::codegen::http::{HeaderMap, HeaderName, HeaderValue, Response};

const EMBEDDED: &str = include_str!("fixtures/stock.obi.json");
const LOCATION_ONLY: &str = include_str!("fixtures/stock.reflect.obi.json");
const WAIT: Duration = Duration::from_secs(5);
const LOOKUP: &str = "/local.b1.Stock/Lookup";
const V1: &str = "/grpc.reflection.v1.ServerReflection/ServerReflectionInfo";
const V1ALPHA: &str = "/grpc.reflection.v1alpha.ServerReflection/ServerReflectionInfo";
/// `StockLevel { count: 7 }` in one uncompressed frame.
const SEVEN: &[u8] = &[0, 0, 0, 0, 2, 8, 7];

type Fields = &'static [(&'static str, &'static [u8])];

/// What the server does after the headers.
#[derive(Clone, Copy, Debug)]
enum Then {
    /// End the stream with this body and nothing after it.
    End(&'static [u8]),
    /// This body, then these trailers.
    Trailers(&'static [u8], Fields),
    /// This body, then reset the stream.
    Reset(&'static [u8], Reason),
    /// This body, then close the connection.
    Close(&'static [u8]),
    /// Close the connection once the request is here, without an answer.
    Vanish,
    /// Close the connection as `Vanish` does, but announce it with GOAWAY.
    GoAway(Reason),
}

#[derive(Clone, Copy, Debug)]
struct Answer {
    status: u16,
    headers: Fields,
    then: Then,
}

const fn grpc(then: Then) -> Answer {
    Answer {
        status: 200,
        headers: &[("content-type", b"application/grpc")],
        then,
    }
}

fn fields(fields: Fields) -> HeaderMap {
    fields
        .iter()
        .map(|(name, value)| {
            let value = HeaderValue::from_bytes(value).expect("a field value");
            (HeaderName::from_static(name), value)
        })
        .collect()
}

/// A server that gives `answer` to every RPC, and the paths it was asked for.
async fn peer(answer: Answer) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("address");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(serve(socket, answer, log.clone()));
        }
    });
    (addr, asked)
}

async fn serve(socket: tokio::net::TcpStream, answer: Answer, log: Arc<Mutex<Vec<String>>>) {
    let mut connection = h2::server::handshake(socket).await.expect("HTTP/2");
    while let Some(Ok((request, mut respond))) = connection.accept().await {
        log.lock().unwrap().push(request.uri().path().to_owned());
        // The request body stays open, so that only the answer ends the RPC.
        let body = request.into_body();
        if matches!(answer.then, Then::Vanish) {
            return;
        }
        if let Then::GoAway(reason) = answer.then {
            connection.abrupt_shutdown(reason);
            let _ = timeout(Duration::from_millis(50), connection.accept()).await;
            return;
        }
        let mut head = Response::new(());
        *head.status_mut() = answer.status.try_into().expect("HTTP status");
        *head.headers_mut() = fields(answer.headers);
        let ends = matches!(answer.then, Then::End(b""));
        let mut stream = respond.send_response(head, ends).expect("headers");
        let mut send = |data: &'static [u8], end| {
            if !data.is_empty() {
                stream
                    .send_data(Bytes::from_static(data), end)
                    .expect("data");
            }
        };
        match answer.then {
            Then::End(data) => send(data, true),
            Then::Trailers(data, trailers) => {
                send(data, false);
                stream.send_trailers(fields(trailers)).expect("trailers");
            }
            Then::Reset(data, reason) => {
                send(data, false);
                // Let what came before leave first.
                let _ = timeout(Duration::from_millis(50), connection.accept()).await;
                stream.send_reset(reason);
            }
            Then::Close(data) => {
                send(data, false);
                let _ = timeout(Duration::from_millis(50), connection.accept()).await;
                return;
            }
            Then::Vanish | Then::GoAway(_) => unreachable!("the connection is gone"),
        }
        drop(body);
    }
}

fn document(fixture: &str, addr: SocketAddr) -> ConformantDocument {
    let text = fixture.replace("PORT", &addr.port().to_string());
    validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
}

fn grant(addr: SocketAddr) -> Grant {
    Grant::new(addr, Duration::from_secs(10)).expect("grant")
}

/// Every event of one unary call, to its terminal.
async fn call(addr: SocketAddr) -> Vec<Event> {
    let document = document(EMBEDDED, addr);
    let binding =
        GrpcBinding::resolve(&document.binding("lookup.rpc").expect("binding")).expect("resolves");
    let input = JsonValue::parse(r#"{"sku":"tea"}"#).expect("test JSON");
    let Interaction::Unary(call) = binding.authorize(&grant(addr)).expect("authorized") else {
        panic!("Lookup is unary");
    };
    let mut outputs = call.start(Some(&input)).expect("dispatched");
    let mut events = Vec::new();
    loop {
        let event = timeout(WAIT, outputs.next()).await.expect("in time");
        let output = matches!(event, Event::Output(_));
        events.push(event);
        if !output {
            return events;
        }
    }
}

async fn reflect(addr: SocketAddr) -> ReflectionFailure {
    let document = document(LOCATION_ONLY, addr);
    let resolution = GrpcBinding::resolve_reflecting(
        &document.binding("lookup.rpc").expect("binding"),
        &grant(addr).authorize_reflection(),
    );
    match timeout(WAIT, resolution).await.expect("in time") {
        Err(ResolveError::Reflection(failure)) => failure,
        other => panic!("not a reflection failure: {other:?}"),
    }
}

const NOT_FOUND: Fields = &[("grpc-status", b"5"), ("grpc-message", b"no%20tea")];

/// (case, answer, how the call and reflection report it)
fn without_a_status() -> Vec<(&'static str, Answer, NoStatus)> {
    let html: Fields = &[("content-type", b"text/html")];
    let http = |status, headers| Answer {
        status,
        headers,
        then: Then::End(b"not gRPC"),
    };
    vec![
        (
            "ended after headers",
            grpc(Then::End(b"")),
            NoStatus::Missing,
        ),
        (
            "ended after a message",
            grpc(Then::End(SEVEN)),
            NoStatus::Missing,
        ),
        (
            "a status that is no number (G-243)",
            grpc(Then::Trailers(b"", &[("grpc-status", b"ok")])),
            NoStatus::Missing,
        ),
        (
            "an empty status",
            grpc(Then::Trailers(b"", &[("grpc-status", b"")])),
            NoStatus::Missing,
        ),
        (
            "trailers without a status",
            grpc(Then::Trailers(SEVEN, &[("x-other", b"1")])),
            NoStatus::Missing,
        ),
        (
            "reset",
            grpc(Then::Reset(b"", Reason::REFUSED_STREAM)),
            NoStatus::Reset { code: 7 },
        ),
        (
            "reset after a message",
            grpc(Then::Reset(SEVEN, Reason::CANCEL)),
            NoStatus::Reset { code: 8 },
        ),
        (
            "connection closed without an answer",
            grpc(Then::Vanish),
            NoStatus::ConnectionLost,
        ),
        (
            "GOAWAY without an answer",
            grpc(Then::GoAway(Reason::ENHANCE_YOUR_CALM)),
            NoStatus::ConnectionLost,
        ),
        (
            "connection closed after headers",
            grpc(Then::Close(b"")),
            NoStatus::ConnectionLost,
        ),
        (
            "connection closed after a message",
            grpc(Then::Close(SEVEN)),
            NoStatus::ConnectionLost,
        ),
        // gRPC's client rules read 404 as UNIMPLEMENTED and 503 as UNAVAILABLE.
        (
            "HTTP 404",
            http(404, html),
            NoStatus::NotGrpc { http_status: 404 },
        ),
        (
            "HTTP 503",
            http(503, html),
            NoStatus::NotGrpc { http_status: 503 },
        ),
        (
            "HTTP 200 that is not gRPC",
            http(200, html),
            NoStatus::NotGrpc { http_status: 200 },
        ),
    ]
}

#[tokio::test]
async fn an_end_the_server_gave_no_status_for_is_never_shown_as_one() {
    for (case, answer, why) in without_a_status() {
        let (addr, asked) = peer(answer).await;
        let events = call(addr).await;
        assert!(
            matches!(events.as_slice(), [Event::Failed(Failure::NoStatus(got))] if *got == why),
            "{case}: {events:?}"
        );
        assert_eq!(*asked.lock().unwrap(), [LOOKUP], "{case}: sent once");
    }
}

/// `SEVEN` is not a reflection answer, so rows with a message are for the call only.
#[tokio::test]
async fn an_end_without_a_status_is_never_a_version_signal() {
    let rows = without_a_status().into_iter().filter(|(_, answer, _)| {
        !matches!(
            answer.then,
            Then::End(SEVEN)
                | Then::Trailers(SEVEN, _)
                | Then::Reset(SEVEN, _)
                | Then::Close(SEVEN)
        ) && answer.status != 404
    });
    let mut count = 0;
    for (case, answer, why) in rows {
        let (addr, asked) = peer(answer).await;
        let version = ReflectionVersion::V1;
        assert_eq!(
            reflect(addr).await,
            ReflectionFailure::NoStatus { version, why },
            "{case}"
        );
        assert_eq!(
            *asked.lock().unwrap(),
            [V1],
            "{case}: v1alpha was not asked"
        );
        count += 1;
    }
    assert_eq!(count, 9);
}

#[tokio::test]
async fn v1alpha_is_asked_when_the_server_says_it_does_not_implement_v1() {
    let own: Fields = &[("grpc-status", b"12")];
    let answers = [
        (
            "in the trailers",
            grpc(Then::Trailers(b"", own)),
            ReflectionFailure::Unavailable,
            vec![V1, V1ALPHA],
        ),
        (
            "in the headers",
            Answer {
                status: 200,
                headers: &[
                    ("content-type", b"application/grpc"),
                    ("grpc-status", b"12"),
                ],
                then: Then::End(b""),
            },
            ReflectionFailure::Unavailable,
            vec![V1, V1ALPHA],
        ),
        (
            "HTTP 404 without a status (G-072)",
            Answer {
                status: 404,
                headers: &[("content-type", b"text/html")],
                then: Then::End(b"not gRPC"),
            },
            ReflectionFailure::Unavailable,
            vec![V1, V1ALPHA],
        ),
        // The controls. A status counts whatever the HTTP status is. The rest is this
        // side's refusals, which tonic also words as UNIMPLEMENTED or as another code.
        (
            "HTTP 404 with another status",
            Answer {
                status: 404,
                headers: &[("grpc-status", b"16")],
                then: Then::End(b""),
            },
            ReflectionFailure::Status {
                version: ReflectionVersion::V1,
                code: Code::Unauthenticated,
            },
            vec![V1],
        ),
        (
            "an unoffered encoding",
            Answer {
                status: 200,
                headers: &[
                    ("content-type", b"application/grpc"),
                    ("grpc-encoding", b"gzip"),
                ],
                then: Then::Trailers(&[1, 0, 0, 0, 1, 0], own),
            },
            ReflectionFailure::Protocol("an answer is compressed"),
            vec![V1],
        ),
        (
            "a broken answer",
            grpc(Then::Trailers(&[7, 0, 0, 0, 0], &[("grpc-status", b"0")])),
            ReflectionFailure::Protocol("an answer cannot be read"),
            vec![V1],
        ),
    ];
    for (case, answer, want, paths) in answers {
        let (addr, asked) = peer(answer).await;
        assert_eq!(reflect(addr).await, want, "{case}");
        assert_eq!(*asked.lock().unwrap(), paths, "{case}");
    }
}

#[tokio::test]
async fn a_servers_status_keeps_its_code_and_message_and_withholds_the_response() {
    let cases: [(&str, Answer, Code, Option<&str>); 6] = [
        (
            "after a response",
            grpc(Then::Trailers(SEVEN, NOT_FOUND)),
            Code::NotFound,
            Some("no tea"),
        ),
        (
            "with no message",
            grpc(Then::Trailers(b"", &[("grpc-status", b"10")])),
            Code::Aborted,
            None,
        ),
        (
            "in the headers of an HTTP error",
            Answer {
                status: 503,
                headers: &[("grpc-status", b"14")],
                then: Then::End(b""),
            },
            Code::Unavailable,
            None,
        ),
        // tonic 0.14.9 panics on these details.
        (
            "beside details that are not base64",
            grpc(Then::Trailers(
                b"",
                &[
                    ("grpc-status", b"3"),
                    ("grpc-status-details-bin", b"!not base64!"),
                ],
            )),
            Code::InvalidArgument,
            None,
        ),
        // tonic 0.14.9 reports UNKNOWN for these messages.
        (
            "beside a message that is not UTF-8",
            grpc(Then::Trailers(
                b"",
                &[("grpc-status", b"3"), ("grpc-message", b"%FF%0a")],
            )),
            Code::InvalidArgument,
            Some("\u{fffd}\n"),
        ),
        (
            "that no code has",
            grpc(Then::Trailers(SEVEN, &[("grpc-status", b"77")])),
            Code::Unknown,
            None,
        ),
    ];
    for (case, answer, want, text) in cases {
        let (addr, _) = peer(answer).await;
        let events = call(addr).await;
        let [Event::Failed(Failure::Status { code, message })] = events.as_slice() else {
            panic!("{case}: {events:?}");
        };
        let message = message.as_ref().map(|message| message.as_untrusted_str());
        assert_eq!((*code, message), (want, text), "{case}");
    }
}

#[tokio::test]
async fn a_response_this_side_cannot_read_is_its_own_failure() {
    let ok: Fields = &[("grpc-status", b"0")];
    let rows: [(&str, &[u8], LocalFailure); 3] = [
        (
            "compressed",
            &[1, 0, 0, 0, 2, 8, 7],
            LocalFailure::ResponseCompressed,
        ),
        (
            "an undefined flag",
            &[2, 0, 0, 0, 2, 8, 7],
            LocalFailure::ResponseMalformed,
        ),
        (
            "half a message",
            &[0, 0, 0, 0, 2, 8],
            LocalFailure::ResponseMalformed,
        ),
    ];
    for (case, data, want) in rows {
        let (addr, _) = peer(grpc(Then::Trailers(data, ok))).await;
        let events = call(addr).await;
        assert!(
            matches!(events.as_slice(), [Event::Failed(Failure::Local(got))] if *got == want),
            "{case}: {events:?}"
        );
    }
}

/// `grpc-encoding` alone compresses nothing: every message says so for itself.
#[tokio::test]
async fn a_response_is_delivered_with_the_servers_ok() {
    let encoded: Fields = &[
        ("content-type", b"application/grpc+proto"),
        ("grpc-encoding", b"gzip"),
    ];
    for headers in [grpc(Then::End(b"")).headers, encoded] {
        let answer = Answer {
            status: 200,
            headers,
            // A status is a number, so this is 0 (GRPC-P-06).
            then: Then::Trailers(SEVEN, &[("grpc-status", b"00")]),
        };
        let (addr, _) = peer(answer).await;
        let events = call(addr).await;
        let seven = JsonValue::parse(r#"{"count":7}"#).expect("test JSON");
        assert!(
            matches!(events.as_slice(), [Event::Output(value), Event::Completed]
                if value.semantic_eq(&seven) == Some(true)),
            "{events:?}"
        );
    }
}
