//! The kind's own conformance cases, put through the SDK's invocation, this bridge and the
//! adapter, against a server that does what each case says (`go-peer/cases.go`).
//!
//! `kind/` holds the cases as the kind's text has them; `kind/format.json` says how they are
//! read. Each case is a test of its own, named by its number:
//!
//!     cargo test --test cases                    all of them
//!     cargo test --test cases -- G-079 G-080     only these
//!
//! A case ends as met (`ok`), not met (`FAILED`), declined or not run (both `ignored`), with
//! the reason. Three things stand between a case and this code, and no others:
//!
//! - The kind's name. The adapter reads the cases' `openbindings.grpc@1` under the name of
//!   its experiment.
//! - Schemas given as `.proto` text, which protoc compiles first, since the adapter reads no
//!   text. Such a case counts apart, as `met with a compiled schema`. With
//!   `CASES_AS_WRITTEN=1` the adapter gets the text itself.
//! - The name `$metadata` in an expression. The project's evaluator takes no such name yet, so
//!   the host's side here (`Jsonata` in `run.rs`) hands it over under another and renames it.
//!   The expression itself stays as it is. This concerns every `output` expression, whether or
//!   not it uses the name; the cases met that way are listed below the counts.
//!
//! Every name in a case leads to the server on 127.0.0.1 through the host's own list of
//! addresses. Nothing is looked up and nothing leaves this computer.
mod case;
mod judge;
#[path = "../../../adapter/tests/go_peer/peer.rs"]
mod peer;
mod run;
mod server;

use std::{
    process::ExitCode,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use case::Case;
use serde_json::Value;

/// How a case ended.
enum Verdict {
    Met {
        compiled: bool,
        renamed: bool,
    },
    NotMet(Vec<String>),
    /// Refused as GRPC-P-12 permits: not exercised, and not met.
    Declined(&'static str),
    NotRun(String),
}

/// The cases, by file, with how many each has to hold.
const FILES: [(&str, usize, &str); 6] = [
    ("data", 160, include_str!("kind/data.json")),
    ("input", 93, include_str!("kind/input.json")),
    ("output", 48, include_str!("kind/output.json")),
    ("exchange", 95, include_str!("kind/exchange.json")),
    ("adaptation", 74, include_str!("kind/adaptation.json")),
    ("context", 31, include_str!("kind/context.json")),
];

fn cases() -> Vec<Case> {
    let mut all: Vec<Case> = Vec::new();
    for (name, count, text) in FILES {
        // An unknown member anywhere in a case stops the run here.
        let cases: Vec<Case> =
            serde_json::from_str(text).unwrap_or_else(|error| panic!("{name}.json: {error}"));
        assert_eq!(cases.len(), count, "{name}.json");
        all.extend(cases);
    }
    let mut ids: Vec<_> = all.iter().map(|case| case.id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), all.len(), "two cases with one number");
    let first: Value = serde_json::from_str(FILES[5].2).expect("JSON");
    for case in first.as_array().expect("a list") {
        notices_an_unknown_member(case);
    }
    all
}

/// Puts a member no case has into each part of one, and requires that it is not passed over.
fn notices_an_unknown_member(case: &Value) {
    for part in [
        "",
        "/host",
        "/steps/0",
        "/expected",
        "/expected/rpc",
        "/expected/rpc/messages/0",
        "/expected/reflection",
    ] {
        let mut changed = case.clone();
        if let Some(Value::Object(members)) = changed.pointer_mut(part) {
            members.insert("unheardOf".into(), true.into());
            let read = serde_json::from_value::<Case>(changed);
            assert!(read.is_err(), "a member added to {part:?} is passed over");
        }
    }
}

fn main() -> ExitCode {
    let as_written = std::env::var_os("CASES_AS_WRITTEN").is_some();
    let mut wanted = Vec::new();
    for argument in std::env::args().skip(1) {
        assert!(
            !argument.starts_with('-') || argument == "--nocapture",
            "{argument} is not understood here; name cases, such as G-079"
        );
        if !argument.starts_with('-') {
            wanted.push(argument);
        }
    }
    let mut cases = cases();
    let known = |name: &String| cases.iter().any(|case| case.id == *name);
    if let Some(unknown) = wanted.iter().find(|name| !known(name)) {
        // Another target's test, when cargo hands one filter to all of them.
        println!("no case {unknown}");
        return ExitCode::SUCCESS;
    }
    cases.retain(|case| wanted.is_empty() || wanted.contains(&case.id));

    peer::built();
    let next = AtomicUsize::new(0);
    let told = Mutex::new([0usize; 5]);
    let under_another_name = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(2, |many| many.get().min(8));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while let Some(case) = cases.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let verdict = verdict(case, as_written);
                    let mut told = told.lock().expect("counts");
                    let title = &case.title;
                    match verdict {
                        Verdict::Met { compiled, renamed } => {
                            if renamed {
                                let mut cases = under_another_name.lock().expect("cases");
                                cases.push(case.id.as_str());
                            }
                            told[usize::from(compiled)] += 1;
                            println!("test {} ... ok", case.id);
                        }
                        Verdict::NotMet(why) => {
                            told[3] += 1;
                            println!("test {} ... FAILED", case.id);
                            println!("  {}: {title} [{}]", case.id, case.rules.join(", "));
                            for line in why {
                                println!("  {}: {}", case.id, line.replace('\n', " "));
                            }
                        }
                        Verdict::Declined(why) => {
                            told[2] += 1;
                            println!("test {} ... ignored, DECLINED, {title}: {why}", case.id);
                        }
                        Verdict::NotRun(why) => {
                            told[4] += 1;
                            println!("test {} ... ignored, {title}: {why}", case.id);
                        }
                    }
                }
            });
        }
    });
    let [written, compiled, declined, not_met, not_run] = told.into_inner().expect("counts");
    let total = written + compiled + declined + not_met + not_run;
    assert_eq!(total, cases.len(), "a case without an end");
    println!(
        "test result: {}. {total} cases, {written} met as written, {compiled} met with a compiled schema, \
         {declined} declined, {not_met} not met, {not_run} not run",
        if not_met == 0 { "ok" } else { "FAILED" }
    );
    let mut cases = under_another_name.into_inner().expect("cases");
    cases.sort_unstable();
    println!(
        "of these, met, evaluator called under another name: {} ({})",
        cases.len(),
        cases.join(", ")
    );
    if not_met == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn verdict(case: &Case, as_written: bool) -> Verdict {
    if let Some(why) = case.not_expressible(as_written) {
        return Verdict::NotRun(why.into());
    }
    let compiled = match case.schema(as_written) {
        Ok(compiled) => compiled,
        Err(why) => return Verdict::NotRun(why),
    };
    let replaced = compiled.is_some() && !as_written;
    // A case of its own runtime, so that nothing of one call is left for the next.
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
            .block_on(run::run(case, compiled, as_written))
    }));
    match ran {
        Ok((why, renamed)) if why.is_empty() => match case.declined() {
            Some(why) => Verdict::Declined(why),
            None => Verdict::Met {
                compiled: replaced,
                renamed,
            },
        },
        Ok((why, _)) => Verdict::NotMet(why),
        Err(panic) => {
            let text = panic.downcast_ref::<String>().map(String::as_str);
            let text = text.or_else(|| panic.downcast_ref::<&str>().copied());
            Verdict::NotMet(vec![format!(
                "the run broke: {}",
                text.unwrap_or("no text")
            )])
        }
    }
}
