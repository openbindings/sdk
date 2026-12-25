//! The server of one case as a child process (`go-peer/cases.go`), and what it wrote down.
use std::{
    collections::BTreeMap,
    io::{BufRead as _, BufReader, Write as _},
    process::{Child, ChildStdin, Command, Stdio},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use crate::{
    case::{Case, compile},
    peer,
};

const PATIENCE: Duration = Duration::from_secs(20);

pub struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::UnboundedReceiver<String>,
    /// Everything it wrote, in order.
    pub record: Vec<Value>,
}

impl Server {
    /// Starts it with what the case says of the server, and waits until it listens.
    pub async fn start(case: &Case) -> (Self, Value) {
        let mut plan = Map::new();
        plan.insert("destinations".into(), json!(case.destinations()));
        if let Some(certificate) = &case.host.certificate {
            plan.insert("certificateNames".into(), json!(certificate.names));
        }
        let host = &case.host;
        let asks = host.asks_for_client_certificate;
        plan.insert("asksForClientCertificate".into(), asks.into());
        plan.insert("refusesConnections".into(), host.refuses_connections.into());
        if let Some(schema) = case.schema() {
            plan.insert("compiled".into(), STANDARD.encode(schema).into());
        } else if let Some(carried) = case.carried() {
            plan.insert("carried".into(), carried.clone());
        }
        let mut services = Map::new();
        for (version, service) in &case.reflection {
            // Its other members go as they are; the server stops at one it does not know.
            let mut service = service.clone();
            if let Some(files) = service.remove("files") {
                let files = files.as_object().expect("files by name");
                // A file is text, which is compiled, or a descriptor, which is sent as it is.
                let texts: BTreeMap<_, _> = (files.iter())
                    .filter_map(|(name, file)| Some((name.as_str(), file.as_str()?)))
                    .collect();
                let given: Vec<_> = files.values().filter(|file| file.is_object()).collect();
                assert_eq!(
                    texts.len() + given.len(),
                    files.len(),
                    "a file of another form"
                );
                service.insert("given".into(), json!(given));
                if !texts.is_empty() {
                    let set = compile(&texts).expect("the server's own schema compiles");
                    service.insert("compiled".into(), STANDARD.encode(set).into());
                }
            }
            services.insert(version.clone(), json!(service));
        }
        plan.insert("reflection".into(), services.into());

        let mut command = Command::new(peer::built());
        command.arg("-cases").env_clear();
        // Windows opens no socket without it.
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("the server starts");
        let stdout = child.stdout.take().expect("piped");
        let (sender, lines) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut server = Self {
            stdin: child.stdin.take(),
            child,
            lines,
            record: Vec::new(),
        };
        server.tell(&plan.into());
        let ready = server.wait("ready").await;
        server.record.clear();
        (server, ready)
    }

    pub fn tell(&mut self, line: &Value) {
        let stdin = self.stdin.as_mut().expect("the server runs");
        writeln!(stdin, "{line}").expect("the server reads");
    }

    /// Records the next line. Stops the case if the server has stopped, which it does at
    /// anything it does not understand.
    pub async fn read(&mut self) {
        let line = self.lines.recv().await.expect("the server stopped");
        self.record
            .push(serde_json::from_str(&line).expect("the server writes JSON"));
    }

    /// The next `event`, however long the record already is.
    async fn wait(&mut self, event: &str) -> Value {
        let from = self.record.len();
        let found = tokio::time::timeout(PATIENCE, async {
            loop {
                self.read().await;
                if let Some(found) = self.record[from..].iter().find(|it| it["event"] == event) {
                    return found.clone();
                }
            }
        });
        found
            .await
            .unwrap_or_else(|_| panic!("no {event} from the server"))
    }

    /// Whether two requests of a method are the same message, and what they are.
    pub async fn same(&mut self, path: &str, a: &str, b: &str) -> (bool, String) {
        self.tell(&json!({"same": {"path": path, "a": a, "b": b}}));
        let answer = self.wait("same").await;
        let detail = answer["detail"].as_str().unwrap_or_default().to_owned();
        (answer["same"] == true, detail)
    }

    /// Every `event`, in order.
    pub fn events(&self, event: &str) -> impl Iterator<Item = &Value> {
        let event = event.to_owned();
        self.record.iter().filter(move |it| it["event"] == event)
    }

    /// The bound RPCs. A stream number is unique only within a connection, so an RPC comes
    /// with everything that was recorded until the next one.
    pub fn rpcs(&self) -> Vec<Opened<'_>> {
        let mut all: Vec<Opened<'_>> = Vec::new();
        for event in &self.record {
            if event["event"] == "open" {
                all.push(Opened {
                    head: event,
                    messages: Vec::new(),
                    half_closed: false,
                    reset: None,
                    cut: 0,
                    rest: 0,
                });
            } else if let Some(open) = all.last_mut()
                && event["stream"] == open.head["stream"]
            {
                match event["event"].as_str() {
                    Some("message") => open.messages.push(event),
                    Some("halfClose") => {
                        open.half_closed = true;
                        open.rest = event["rest"].as_u64().expect("a number");
                    }
                    Some("reset") => open.reset = event["code"].as_str(),
                    Some("cut") => open.cut = event["errno"].as_i64().expect("a number"),
                    _ => {}
                }
            }
        }
        all
    }

    /// Lets it end by itself, so that a crash is seen.
    pub async fn finish(mut self) {
        drop(self.stdin.take());
        self.wait("bye").await;
        let ended = tokio::time::timeout(PATIENCE, async {
            loop {
                if let Some(status) = self.child.try_wait().expect("the server's status") {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        let status = ended.await.expect("the server ends");
        assert!(status.success(), "the server: {status}");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One bound RPC as the server saw it.
pub struct Opened<'a> {
    pub head: &'a Value,
    pub messages: Vec<&'a Value>,
    pub half_closed: bool,
    pub reset: Option<&'a str>,
    /// The system's number for the error in which its connection ended, or 0.
    pub cut: i64,
    /// Octets after the last whole message.
    pub rest: u64,
}
