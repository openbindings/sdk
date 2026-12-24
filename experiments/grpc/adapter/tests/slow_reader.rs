//! A slow reader holds the sender back. The peer is grpc-go in its own process; what it
//! could send while the reader stands still is its own count, and the bytes are those it
//! handed to its socket. Memory is this process's live heap, counted by the allocator,
//! so these tests run one at a time.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering},
};

#[path = "go_peer/peer.rs"]
mod peer;

use grpc_kind_trial::NoStatus;
use peer::{GATHER, MANY, Peer, TALK, item, output, rest};
use tokio::sync::Mutex;

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static ALONE: Mutex<()> = Mutex::const_new(());

fn grown(by: usize) {
    let live = LIVE.fetch_add(by, Ordering::Relaxed) + by;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

// SAFETY: every call goes to the system allocator unchanged; only sizes are counted.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grown(layout.size());
        // SAFETY: the caller's contract, passed on.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller's contract, passed on.
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static HEAP: Counting = Counting;

/// The heap in use now, from which `peak` counts.
fn begin() -> usize {
    let live = LIVE.load(Ordering::Relaxed);
    PEAK.store(live, Ordering::Relaxed);
    live
}

fn peak(base: usize) -> usize {
    PEAK.load(Ordering::Relaxed).saturating_sub(base)
}

const KIB: usize = 1 << 10;
const MIB: usize = 1 << 20;
/// More than any buffer between the two could hold, at every size below.
const ENDLESS: usize = 50_000_000;
/// The peer's bytes on the socket while the reader stands still: the HTTP/2 window this
/// client opens is 2 MiB, and frame headers and what the kernel holds come on top.
const HELD: usize = 4 * MIB;

/// The reader takes one value and stands still. The peer must come to a stop too.
async fn stalled(size: usize, heap: usize) {
    let _alone = ALONE.lock().await;
    let mut peer = Peer::start(&[]).await;
    let base = begin();
    let mut outputs = peer.single(MANY, &format!("recv 1;send {ENDLESS} {size}"));
    assert_eq!(output(&mut outputs).await, 1);
    let stood = peer.standstill().await;
    let held = peak(base);
    println!(
        "MEASURED reader still, {size} byte pad: {} messages sent, {} KiB on the socket, {} KiB of heap here",
        stood.sent,
        stood.wrote / KIB,
        held / KIB
    );
    assert!(stood.sent < ENDLESS);
    assert!(stood.wrote <= HELD + 2 * size, "{stood:?}");
    assert!(held <= heap, "{held} bytes of heap");

    // Reading on lets the peer go on: nothing lost, nothing twice, in order.
    let more = u32::try_from(stood.sent.min(3000)).expect("few") + 20;
    for number in 2..=more {
        assert_eq!(output(&mut outputs).await, number);
    }
    let after = peer.standstill().await;
    assert!(after.sent > stood.sent, "{stood:?} then {after:?}");
    assert!(peak(base) <= heap, "{} bytes of heap", peak(base));
    outputs.cancel();
    peer.event("done", |_| true).await;
    let log = peer.finish().await;
    log.assert_cancelled(MANY);
}

#[tokio::test]
async fn a_still_reader_stops_a_peer_with_small_messages() {
    stalled(3 * KIB, 8 * MIB).await;
}

#[tokio::test]
async fn a_still_reader_stops_a_peer_with_large_messages() {
    stalled(1023 * KIB, 16 * MIB).await;
}

/// The window counts bytes and not messages, so tiny messages are the most a peer can make
/// this side hold for each byte it sends. h2 guards against that: past a number of unread
/// small frames it closes the connection (`tests/tiny_frames.rs`). A wider limit would let a
/// hostile server take more memory from a caller that stands still, so it is kept by
/// decision, and the call is lost rather than held back. The caller gets every value that had
/// come, and then the reason.
#[tokio::test]
async fn a_still_reader_loses_a_peer_with_tiny_messages_and_learns_why() {
    let _alone = ALONE.lock().await;
    let mut peer = Peer::start(&[]).await;
    let base = begin();
    let mut outputs = peer.single(MANY, &format!("recv 1;send {ENDLESS} 0"));
    assert_eq!(output(&mut outputs).await, 1);
    peer.event("done", |_| true).await;
    let held = peak(base);
    let (values, ended) = rest(&mut outputs).await;
    println!(
        "MEASURED reader still, tiny messages: {} more values, {} KiB of heap here, {ended:?}",
        values.len(),
        held / KIB
    );
    assert_eq!(ended, peer::no_status(NoStatus::SmallFrames));
    let count = u32::try_from(values.len()).expect("few");
    assert!(count > 1000, "{count}");
    assert_eq!(values, (2..2 + count).collect::<Vec<_>>());
    assert!(held <= 16 * MIB, "{held} bytes of heap");
    assert_eq!(peer.finish().await.calls(), [MANY]);
}

/// 96 MB through a reader that keeps up: memory follows the window, not the stream.
#[tokio::test]
async fn a_long_stream_needs_no_more_memory_than_a_short_one() {
    let _alone = ALONE.lock().await;
    let peer = Peer::start(&[]).await;
    let base = begin();
    let mut outputs = peer.single(MANY, "recv 1;send 3200 30000");
    for number in 1..=3200 {
        assert_eq!(output(&mut outputs).await, number);
    }
    assert_eq!(rest(&mut outputs).await, (vec![], Ok(())));
    println!(
        "MEASURED 96 MB read through: {} KiB of heap",
        peak(base) / KIB
    );
    assert!(peak(base) <= 8 * MIB, "{}", peak(base));
    let log = peer.finish().await;
    assert_eq!(log.calls(), [MANY]);
    assert_eq!((log.done("out"), log.done("code")), ("3200", "OK"));
}

/// The other way round: the peer never reads, so the caller's sends come to a stop.
async fn unread(method: &str, size: usize, heap: usize) {
    let _alone = ALONE.lock().await;
    let mut peer = Peer::start(&[]).await;
    let base = begin();
    let (mut inputs, mut outputs) = if method == GATHER {
        peer.gather(GATHER, "gate read;recv all;send 1 0")
    } else {
        peer.talk("gate read;recv all;send 1 0")
    };
    let mut accepted = 0;
    let still = std::time::Duration::from_millis(600);
    loop {
        let next = item(accepted + 1, size);
        match tokio::time::timeout(still, inputs.send(&next)).await {
            Ok(sent) => sent.expect("accepted"),
            Err(_) => break,
        }
        accepted += 1;
        assert!(accepted < 2_000_000, "nothing holds the caller back");
    }
    let stood = peer.progress().await;
    println!(
        "MEASURED peer not reading, {size} byte pad: {accepted} sends accepted, {} KiB read by its socket, {} KiB of heap here",
        stood.read / KIB,
        peak(base) / KIB
    );
    assert_eq!(stood.received, 0);
    assert!(stood.read <= HELD + 2 * size, "{stood:?}");
    assert!(peak(base) <= heap, "{} bytes of heap", peak(base));

    // The peer reads after all: it gets exactly the accepted ones, in order.
    peer.command("open read");
    inputs.close().expect("closed");
    assert_eq!(rest(&mut outputs).await, (vec![1], Ok(())));
    let log = peer.finish().await;
    assert_eq!(log.calls(), [method]);
    assert_eq!(log.done("in"), accepted.to_string());
    assert_eq!((log.done("disorder"), log.done("code")), ("0", "OK"));
}

#[tokio::test]
async fn a_peer_that_does_not_read_stops_small_sends() {
    unread(GATHER, 3 * KIB, 8 * MIB).await;
}

#[tokio::test]
async fn a_peer_that_does_not_read_stops_large_sends() {
    unread(TALK, 1023 * KIB, 16 * MIB).await;
}

#[tokio::test]
async fn a_peer_that_does_not_read_stops_tiny_sends() {
    unread(TALK, 0, 16 * MIB).await;
}

/// A deadline ends a call whose reader stands still, and frees what it held.
#[tokio::test]
async fn a_deadline_ends_a_still_reader_and_frees_its_memory() {
    let _alone = ALONE.lock().await;
    let mut peer = Peer::start(&[]).await;
    // The adapter reads its bundled files once in a process and keeps them.
    drop(peer.call(MANY, "recv 1"));
    let base = begin();
    let grant = peer.grant(
        &format!("recv 1;send {ENDLESS} {}", 30 * KIB),
        std::time::Duration::from_secs(2),
    );
    let mut outputs = peer::start_single(peer.call_with(MANY, &grant));
    assert_eq!(output(&mut outputs).await, 1);
    peer.event("done", |_| true).await;
    let (values, ended) = rest(&mut outputs).await;
    println!("caller: {} more values, {ended:?}", values.len());
    let count = u32::try_from(values.len()).expect("few");
    assert_eq!(values, (2..2 + count).collect::<Vec<_>>());
    assert!(peer::timed_out(&ended), "{ended:?}");
    drop(outputs);
    let log = peer.finish().await;
    assert_eq!(log.calls(), [MANY]);
    drop(log);
    // The connection is given up on its own, a little after the call.
    let ended = std::time::Instant::now();
    let mut left = usize::MAX;
    while left > MIB && ended.elapsed().as_secs() < 5 {
        left = LIVE.load(Ordering::Relaxed).saturating_sub(base);
        println!(
            "MEASURED {} KiB of heap left {} ms after the end",
            left / KIB,
            ended.elapsed().as_millis()
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(left <= MIB, "{left} bytes stay");
}
