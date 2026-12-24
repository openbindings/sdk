//! Sockets counted from the inside, in a program of its own because the count is the
//! whole process's. The peer here has stopped reading, so it cannot see the close that
//! `connection.rs` waits for. Loopback 127.0.0.1 only.
#![cfg(unix)]
use std::time::Duration;

use grpc_kind_trial::{Grant, GrpcBinding, Interaction};
use openbindings::{JsonValue, validate_document};
use tokio::{io::AsyncWriteExt, net::TcpListener, time::sleep};

const EMBEDDED: &str = include_str!("fixtures/stock.obi.json");
/// SETTINGS that open every stream's window, and WINDOW_UPDATE for the connection's.
const WIDE: &[u8] = &[
    0, 0, 6, 4, 0, 0, 0, 0, 0, 0, 4, 0x7f, 0xff, 0xff, 0xff, //
    0, 0, 4, 8, 0, 0, 0, 0, 0, 0x7f, 0xff, 0, 0,
];
/// More than the socket buffers between the two hold, and less than the SDK reads as JSON.
const LARGE: usize = 16 * 1024 * 1024;

fn open_files() -> usize {
    std::fs::read_dir("/dev/fd").expect("open files").count()
}

#[tokio::test]
async fn a_peer_that_stops_reading_cannot_keep_the_socket_of_a_cancelled_call() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("address");
    let text = EMBEDDED.replace("PORT", &addr.port().to_string());
    let document = validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI");
    let binding =
        GrpcBinding::resolve(&document.binding("lookup.rpc").expect("binding")).expect("resolves");
    let grant = Grant::new(addr, Duration::from_secs(60))
        .expect("grant")
        .with_max_message_bytes(2 * LARGE);
    let input = format!(r#"{{"sku":"{}"}}"#, "x".repeat(LARGE));
    let input = JsonValue::parse(&input).expect("test JSON");
    let before = open_files();
    let Interaction::Unary(call) = binding.authorize(&grant).expect("authorized") else {
        panic!("Lookup is unary");
    };
    let mut outputs = call.start(Some(&input)).expect("dispatched");
    let (mut peer, _) = listener.accept().await.expect("accepted");
    peer.write_all(WIDE).await.expect("windows");
    // Until the request has filled what the two sockets hold.
    sleep(Duration::from_secs(1)).await;
    assert_eq!(open_files(), before + 2, "one socket at each end");
    outputs.cancel();
    sleep(Duration::from_secs(2)).await;
    assert_eq!(open_files(), before + 1, "only the peer's end is left");
}
