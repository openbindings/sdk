//! The independent peer as a child process, what it wrote down, and calls to it through
//! the adapter. The peer is `experiments/grpc/go-peer`: grpc-go, or with `-raw`
//! hand-written HTTP/2 frames. Every binding carries the descriptors the peer itself
//! printed, so nothing here restates its schema.
//!
//! `TRAFFIC_PEER` names a built peer. Without it, it is built here from the module
//! cache, offline, with the `go` on the path, which must be 1.25.13. Without one the
//! tests fail; they never skip.
//! `TRAFFIC_PEER_LIE` makes the peer misbehave, to show that a test notices.
#![allow(dead_code)]
use std::{
    collections::HashMap,
    io::{BufRead as _, BufReader, ErrorKind, Write as _},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::OnceLock,
    time::Duration,
};

#[path = "../cut_off/mod.rs"]
pub mod cut_off;

use grpc_kind_trial::{
    Bidirectional, ClientStreaming, Event, Failure, Grant, GrpcBinding, Inputs, Interaction,
    LocalFailure, NoStatus, Outputs, PROTOTYPE_KIND,
};
use openbindings::{ConformantDocument, JsonValue, validate_document};
use tokio::{sync::mpsc, time::sleep};

const GO: &str = "go1.25.13";
const GRPC_GO: &str = "v1.82.1";

pub const DEADLINE: Duration = Duration::from_secs(30);
/// Bounds every wait here.
const WAIT: Duration = Duration::from_secs(40);
/// How soon the peer sees that a call was given up. Far below [`DEADLINE`], which would
/// end the call anyway and so hide a cancellation that did nothing.
const SOON: Duration = Duration::from_secs(10);
/// How long a replayed or retried call gets to show up in the peer's record.
const SETTLE: Duration = Duration::from_millis(300);

pub const ONE: &str = "/local.traffic.v1.Traffic/One";
pub const MANY: &str = "/local.traffic.v1.Traffic/Many";
pub const GATHER: &str = "/local.traffic.v1.Traffic/Gather";
pub const TALK: &str = "/local.traffic.v1.Traffic/Talk";
pub const ODD_ONE: &str = "/local.traffic.v1.Odd/One";
pub const ODD_GATHER: &str = "/local.traffic.v1.Odd/Gather";

/// The operation and binding name of a method, such as `odd.one`.
pub fn name(method: &str) -> String {
    let (service, method) = method.rsplit_once('/').expect("a route");
    let (_, service) = service.rsplit_once('.').expect("a package");
    format!("{service}.{method}").to_lowercase()
}

pub fn built() -> &'static Path {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT.get_or_init(|| {
        if let Some(path) = std::env::var_os("TRAFFIC_PEER") {
            return path.into();
        }
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../go-peer");
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "trafficpeer-{}{}",
            env!("CARGO_CRATE_NAME"),
            std::env::consts::EXE_SUFFIX
        ));
        let status = Command::new("go")
            .args(["build", "-o"])
            .arg(&path)
            .arg(".")
            .current_dir(source)
            .envs([
                ("GOTOOLCHAIN", "local"),
                ("GOWORK", "off"),
                ("GOPROXY", "off"),
                ("GOSUMDB", "off"),
                ("CGO_ENABLED", "0"),
            ])
            .status()
            .expect("the peer needs the go tool, or TRAFFIC_PEER");
        assert!(status.success(), "the peer does not build: {status}");
        path
    })
}

/// One event the peer wrote, by field name.
pub type Record = HashMap<String, String>;

pub struct Peer {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::UnboundedReceiver<String>,
    seen: Vec<Record>,
    pub addr: SocketAddr,
    descriptors: String,
    tls: bool,
}

/// The public test certificates of the adapter's own TLS tests.
pub const CERTIFICATES: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/../adapter/tests/fixtures/tls");

impl Peer {
    pub async fn start(args: &[&str]) -> Self {
        let mut command = Command::new(built());
        command.args(args);
        if let Ok(lie) = std::env::var("TRAFFIC_PEER_LIE") {
            command.args(["-lie", &lie]);
        }
        command.env_clear();
        // Windows opens no socket without it.
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("the peer starts");
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let (sender, lines) = mpsc::unbounded_channel();
        // Owned by `Peer` from here on, so any later panic still reaps the child.
        let mut peer = Self {
            child,
            stdin,
            lines,
            seen: Vec::new(),
            addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            descriptors: String::new(),
            tls: args.contains(&"-tls"),
        };
        // A thread, so reading never waits for the runtime that drives the client.
        let stdout = stdout.expect("piped stdout");
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut ready = peer.event("ready", |_| true).await;
        assert_eq!(
            (ready["go"].as_str(), ready["grpc"].as_str()),
            (GO, GRPC_GO),
            "the peer is not the one these tests were written for"
        );
        peer.addr = ready["addr"].parse().expect("the peer's address");
        peer.descriptors = ready.remove("descriptors").expect("descriptors");
        peer
    }

    /// The next event, or `None` once the peer's stdout has ended.
    async fn read(&mut self) -> Option<Record> {
        let line = bounded("a peer event", self.lines.recv()).await?;
        let record: Record = line
            .split('\t')
            .map(|field| field.split_once('=').expect("key=value"))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
        if record["event"] != "ready" {
            println!("peer: {line}");
        }
        self.seen.push(record.clone());
        Some(record)
    }

    /// The first `event` that `matches`, already written or still to come.
    pub async fn event(&mut self, event: &str, matches: impl Fn(&Record) -> bool) -> Record {
        let wanted = |record: &Record| record["event"] == event && matches(record);
        if let Some(record) = self.seen.iter().find(|record| wanted(record)) {
            return record.clone();
        }
        loop {
            let record = self
                .read()
                .await
                .unwrap_or_else(|| panic!("the peer ended without the event {event}"));
            if wanted(&record) {
                return record;
            }
        }
    }

    /// The peer's handler ends soon, which only a cancellation can bring about here.
    pub async fn given_up(&mut self) {
        let ended = tokio::time::timeout(SOON, self.event("done", |_| true)).await;
        assert!(
            ended.is_ok(),
            "the peer does not see that the call was given up"
        );
    }

    /// Waits until the handler is at a step that waits, such as `hold`.
    pub async fn at(&mut self, step: &str) {
        self.event("at", |record| record["step"] == step).await;
    }

    pub fn command(&mut self, command: &str) {
        let stdin = self.stdin.as_mut().expect("the peer is running");
        writeln!(stdin, "{command}").expect("the peer reads commands");
    }

    /// The peer's counters now: messages sent and received, socket bytes written and read.
    pub async fn progress(&mut self) -> Progress {
        self.command("progress");
        loop {
            let record = self.read().await.expect("the peer is running");
            if record["event"] == "progress" {
                let number = |key: &str| record[key].parse().expect("a number");
                return Progress {
                    sent: number("sent"),
                    received: number("received"),
                    wrote: number("wrote"),
                    read: number("read"),
                };
            }
        }
    }

    /// The counters once they have stood still for 600 ms.
    pub async fn standstill(&mut self) -> Progress {
        let mut last = self.progress().await;
        let mut same = 0;
        while same < 3 {
            sleep(Duration::from_millis(200)).await;
            let now = self.progress().await;
            same = if now == last { same + 1 } else { 0 };
            last = now;
        }
        last
    }

    /// End the peer's process at once, as a crash would.
    pub fn kill(&mut self) {
        self.child.kill().expect("the peer is running");
    }

    /// Allow a stray call to arrive, end the peer and return its whole record.
    pub async fn finish(mut self) -> Log {
        sleep(SETTLE).await;
        drop(self.stdin.take());
        while self.read().await.is_some() {}
        let exit = bounded("the peer's exit", async {
            loop {
                if let Some(exit) = self.child.try_wait().expect("the peer's status") {
                    return exit;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(exit.success(), "{exit}");
        let seen = std::mem::take(&mut self.seen);
        assert_eq!(seen.last().expect("a record")["event"], "bye");
        Log(seen)
    }

    /// Every method of the peer as an operation with one binding, all to one source.
    /// `embedded` carries the peer's descriptors; without them only reflection answers.
    pub fn document(&self, embedded: bool) -> ConformantDocument {
        let methods = [ONE, MANY, GATHER, TALK, ODD_ONE, ODD_GATHER];
        let content = if embedded {
            format!(r#","content":{}"#, self.descriptors)
        } else {
            String::new()
        };
        let scheme = if self.tls { "grpcs" } else { "grpc" };
        let operations = methods.map(|method| format!(r#""{}":{{}}"#, name(method)));
        let bindings = methods.map(|method| {
            let (name, selector) = (name(method), &method[1..]);
            format!(
                r#""{name}":{{"operation":"{name}","source":"rpc","data":{{"selector":"{selector}"}}}}"#
            )
        });
        let text = format!(
            r#"{{"openbindings":"0.2.0","operations":{{{}}},
                "sources":{{"rpc":{{"kind":"{PROTOTYPE_KIND}","data":{{"location":"{scheme}://{}"{content}}}}}}},
                "bindings":{{{}}}}}"#,
            operations.join(","),
            self.addr,
            bindings.join(",")
        );
        validate_document(text.as_bytes())
            .expect("supported version")
            .conformant()
            .expect("a conformant OBI")
    }

    /// The peer's grant with this script, for one call.
    pub fn grant(&self, script: &str, deadline: Duration) -> Grant {
        let grant = Grant::new(self.addr, deadline)
            .and_then(|grant| grant.with_metadata("x-script", script))
            .expect("a grant");
        if !self.tls {
            return grant;
        }
        let ca = std::fs::read(Path::new(CERTIFICATES).join("ca.pem")).expect("the test CA");
        grant.with_tls_ca(&ca).expect("a grant for TLS")
    }

    pub fn call_with(&self, method: &str, grant: &Grant) -> Interaction {
        let document = self.document(true);
        GrpcBinding::resolve(&document.binding(&name(method)).expect("binding key"))
            .expect("the binding resolves")
            .authorize(grant)
            .expect("authorized")
    }

    pub fn call(&self, method: &str, script: &str) -> Interaction {
        self.call_with(method, &self.grant(script, DEADLINE))
    }

    /// The schema by reflection, then the call, as one attempt.
    pub async fn attempt(&self, method: &str, script: &str) -> Interaction {
        let grant = self.grant(script, DEADLINE).authorize_reflection();
        let document = self.document(false);
        let binding = document.binding(&name(method)).expect("binding key");
        let attempt = GrpcBinding::attempt(&binding, &grant);
        bounded("the attempt", attempt)
            .await
            .expect("the peer reflects")
            .1
    }

    /// A unary or server-streaming call, dispatched with one item.
    pub fn single(&self, method: &str, script: &str) -> Outputs {
        start_single(self.call(method, script))
    }

    pub fn gather(&self, method: &str, script: &str) -> (Inputs, Outputs) {
        start_gather(self.call(method, script))
    }

    pub fn talk(&self, script: &str) -> (Inputs, Outputs) {
        start_talk(self.call(TALK, script))
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub sent: usize,
    pub received: usize,
    pub wrote: usize,
    pub read: usize,
}

pub fn start_single(call: Interaction) -> Outputs {
    match call {
        Interaction::Unary(call) => call.start(Some(&item(1, 0))),
        Interaction::ServerStreaming(call) => call.start(Some(&item(1, 0))),
        other => panic!("{other:?} takes a stream of inputs"),
    }
    .expect("dispatched")
}

pub fn start_gather(call: Interaction) -> (Inputs, Outputs) {
    match call {
        Interaction::ClientStreaming(call) => ClientStreaming::start(call),
        other => panic!("{other:?} is not client streaming"),
    }
}

pub fn start_talk(call: Interaction) -> (Inputs, Outputs) {
    match call {
        Interaction::Bidirectional(call) => Bidirectional::start(call),
        other => panic!("{other:?} is not bidirectional"),
    }
}

/// An input with this number and a pad of `size` bytes, a multiple of three.
pub fn item(seq: u32, size: usize) -> JsonValue {
    assert_eq!(size % 3, 0, "whole base64 groups");
    let pad = "A".repeat(size / 3 * 4);
    JsonValue::parse(format!(r#"{{"seq":{seq},"text":"caller","pad":"{pad}"}}"#)).expect("JSON")
}

/// The number of an output. protobuf leaves out a zero.
pub fn seq(value: &JsonValue) -> u32 {
    let text = value.text();
    let Some((_, rest)) = text.split_once(r#""seq":"#) else {
        return 0;
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().expect("a number")
}

pub async fn bounded<T>(what: &str, wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, wait)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

pub async fn next(outputs: &mut Outputs) -> Event {
    bounded("an output", outputs.next()).await
}

pub async fn output(outputs: &mut Outputs) -> u32 {
    match next(outputs).await {
        Event::Output(value) => seq(&value),
        other => panic!("expected an output, got {other:?}"),
    }
}

/// Every output's number up to the terminal, and how the call ended for the caller.
pub async fn rest(outputs: &mut Outputs) -> (Vec<u32>, Result<(), Failure>) {
    let mut numbers = Vec::new();
    loop {
        match next(outputs).await {
            Event::Output(value) => numbers.push(seq(&value)),
            Event::Completed => return (numbers, Ok(())),
            // The server's message is compared where a test is about it.
            Event::Failed(Failure::Status { code, .. }) => return (numbers, status(code)),
            Event::Failed(failure) => return (numbers, Err(failure)),
        }
    }
}

pub fn status(code: grpc_kind_trial::Code) -> Result<(), Failure> {
    Err(Failure::Status {
        code,
        message: None,
    })
}

/// The timeout ended the call. Either side may see it first (GRPC-P-58): this one, or the
/// server, which then answers DEADLINE_EXCEEDED or, as grpc-go also does, only resets the
/// stream with CANCEL.
pub fn timed_out(ended: &Result<(), Failure>) -> bool {
    *ended == local(LocalFailure::DeadlineElapsed)
        || *ended == status(grpc_kind_trial::Code::DeadlineExceeded)
        || *ended == no_status(NoStatus::Reset { code: 8 })
}

pub fn local(failure: LocalFailure) -> Result<(), Failure> {
    Err(Failure::Local(failure))
}

pub fn no_status(why: NoStatus) -> Result<(), Failure> {
    Err(Failure::NoStatus(why))
}

/// The peer's complete record.
pub struct Log(pub Vec<Record>);

impl Log {
    pub fn events<'s>(&'s self, event: &'s str) -> impl Iterator<Item = &'s Record> {
        self.0.iter().filter(move |record| record["event"] == event)
    }

    /// Every call that arrived, in order. Exact, so a retry or a replay fails it.
    pub fn calls(&self) -> Vec<&str> {
        self.events("call")
            .map(|record| record["method"].as_str())
            .collect()
    }

    /// Our side's last word to the peer was `event` (`goaway` or `rst`) with `code`, and it
    /// closed while the peer was still sending ([`cut_off`]).
    #[track_caller]
    pub fn assert_last_word(&self, event: &str, code: &str) {
        let codes: Vec<_> = self.events(event).map(|record| &record["code"]).collect();
        let end = self.end_of_only_connection();
        assert!(
            self.last_word(cfg!(windows), event, code),
            "{event}: {codes:?}, then {end:?}"
        );
        if codes.is_empty() {
            cut_off::say(code);
        }
    }

    pub fn last_word(&self, windows: bool, event: &str, code: &str) -> bool {
        let codes: Vec<_> = self.events(event).map(|record| &record["code"]).collect();
        codes == [code]
            || codes.is_empty() && cut_off::dropped_on(windows, self.end_of_only_connection())
    }

    /// How the peer's reading from its only connection ended, `None` for a plain end.
    pub fn end_of_only_connection(&self) -> Option<ErrorKind> {
        let mut ends = self.events("connend");
        let end = ends.next().expect("the connection ended");
        assert!(ends.next().is_none(), "more than one connection ended");
        cut_off::kind(end["errno"].parse().expect("a number"))
    }

    /// The numbers of the messages the handler received (`in`) or sent (`out`).
    pub fn numbers(&self, direction: &str) -> Vec<u32> {
        self.events(direction)
            .map(|record| record["seq"].parse().expect("a number"))
            .collect()
    }

    /// One field of the only call's `done` event.
    pub fn done(&self, field: &str) -> &str {
        let mut done = self.events("done");
        let record = done.next().expect("the handler ended");
        assert!(done.next().is_none(), "more than one call ended");
        &record[field]
    }

    /// Exactly one connection carried exactly one call, to `method`; the handler
    /// received and sent these numbers in this order, and ended with `code`.
    #[track_caller]
    pub fn assert_one(&self, method: &str, received: &[u32], sent: &[u32], code: &str) {
        assert_eq!(self.calls(), [method]);
        assert_eq!(self.events("conn").count(), 1, "connections");
        assert_eq!(self.numbers("in"), received, "received by the peer");
        assert_eq!(self.numbers("out"), sent, "sent by the peer");
        assert_eq!(self.done("disorder"), "0", "order at the peer");
        assert_eq!(self.done("code"), code);
    }

    /// The only call was reset or lost, and the handler never read a half-close.
    #[track_caller]
    pub fn assert_cancelled(&self, method: &str) {
        assert_eq!(self.calls(), [method]);
        assert_eq!(self.done("ctx"), "context canceled");
        assert_eq!(self.events("end").count(), 1);
    }
}
