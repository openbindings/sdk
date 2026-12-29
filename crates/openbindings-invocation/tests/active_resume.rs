//! Poll an already started provider during another call's cancellation wake.
//! Uses only public handles and no runtime, timers or task-order assumptions.
use openbindings::JsonValue;
use openbindings_invocation::{CancellationToken, Invocation, InvocationLimits, OutputEvent};
use std::{
    future::Future,
    pin::{Pin, pin},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc,
    },
    task::{Context, Poll, Wake, Waker},
};

fn value(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}

fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

struct First<F>(usize, Arc<Mutex<Option<F>>>);
impl<F: FnOnce(usize) + Send + 'static> Wake for First<F> {
    fn wake(self: Arc<Self>) {
        let action = self.1.lock().unwrap().take();
        if let Some(action) = action {
            action(self.0);
        }
    }
}

#[derive(Default)]
struct Ledger {
    starts: AtomicUsize,
    resumed: AtomicUsize,
    received: AtomicUsize,
    effects: AtomicUsize,
}

fn exercise(shared: bool, prefix: bool) {
    let stop = CancellationToken::new();
    let parent = if shared {
        stop.clone()
    } else {
        CancellationToken::new()
    };
    let gate = CancellationToken::new();
    let ledger = Arc::new(Ledger::default());
    let make = || {
        let ledger = ledger.clone();
        let gate = gate.clone();
        Invocation::new(
            InvocationLimits::default(),
            parent.clone(),
            move |mut io, _| {
                ledger.starts.fetch_add(1, SeqCst);
                async move {
                    if prefix {
                        io.send(value("7")).await?;
                        io.send(value("8")).await?;
                    }
                    gate.cancelled().await;
                    ledger.resumed.fetch_add(1, SeqCst);
                    let input = io.next().await.unwrap();
                    ledger.received.fetch_add(1, SeqCst);
                    assert_eq!(input.text(), "1");
                    ledger.effects.fetch_add(1, SeqCst);
                    Ok(())
                }
            },
        )
        .unwrap()
        .with_selected_binding("k".into())
        .split()
    };
    let (mut a, mut left) = make();
    let (mut b, mut right) = make();
    for (input, output) in [(&mut a, &mut left), (&mut b, &mut right)] {
        assert_eq!(poll(pin!(input.send(value("1")))), Poll::Ready(Ok(())));
        let first = poll(pin!(output.next_frame()));
        if prefix {
            let Poll::Ready(Some(frame)) = first else {
                panic!("first output")
            };
            assert_eq!(frame.binding.as_deref(), Some("k"));
            assert!(matches!(frame.event,OutputEvent::Output(v) if v.text()=="7"));
        } else {
            assert!(first.is_pending())
        }
        assert!(output.control().outcome().is_none());
    }
    assert_eq!(ledger.starts.load(SeqCst), 2);
    assert_eq!(ledger.resumed.load(SeqCst), 0);

    let signal = stop.clone();
    let parent_at_wake = parent.clone();
    let (tx, rx) = mpsc::channel();
    let action = Arc::new(Mutex::new(Some(move |id: usize| {
        assert!(signal.is_cancelled());
        assert_eq!(parent_at_wake.is_cancelled(), shared);
        // Waking A implies its relay already ran, so drive B. Waking B
        // or the independent witness first leaves A's relay outstanding.
        let output = if id == 1 { &mut right } else { &mut left };
        assert!(output.control().outcome().is_none());
        gate.cancel();
        if prefix {
            let Poll::Ready(Some(frame)) = poll(pin!(output.next_frame())) else {
                panic!("queued output")
            };
            assert!(frame.binding.is_none());
            assert!(matches!(frame.event,OutputEvent::Output(v) if v.text()=="8"));
        }
        let Poll::Ready(Some(frame)) = poll(pin!(output.next_frame())) else {
            panic!("terminal")
        };
        assert_eq!(frame.binding.as_deref(), (!prefix).then_some("k"));
        let terminal = match frame.event {
            OutputEvent::Error(error) => error.code().to_string(),
            OutputEvent::Complete => "complete".to_string(),
            _ => panic!("unexpected frame"),
        };
        let unread = output.control().undelivered_inputs().unwrap();
        assert!(matches!(poll(pin!(output.next_frame())), Poll::Ready(None)));
        tx.send((terminal, unread)).unwrap();
    })));
    let wake = |id| Waker::from(Arc::new(First(id, action.clone())));
    let mut witness = pin!(stop.cancelled());
    let mut wa = pin!(a.closed());
    let mut wb = pin!(b.closed());
    assert!(
        witness
            .as_mut()
            .poll(&mut Context::from_waker(&wake(0)))
            .is_pending()
    );
    assert!(
        wa.as_mut()
            .poll(&mut Context::from_waker(&wake(1)))
            .is_pending()
    );
    assert!(
        wb.as_mut()
            .poll(&mut Context::from_waker(&wake(2)))
            .is_pending()
    );
    stop.cancel();
    let (terminal, unread) = rx.try_recv().unwrap();
    let counts = [
        ledger.starts.load(SeqCst),
        ledger.resumed.load(SeqCst),
        ledger.received.load(SeqCst),
        ledger.effects.load(SeqCst),
    ];
    println!(
        "active shared={shared} prefix={prefix} counts={counts:?} terminal={terminal} unread={unread}"
    );
    let allowed = usize::from(!shared);
    assert_eq!(counts, [2, allowed, allowed, allowed]);
    assert_eq!(terminal, if shared { "ERR_CANCELLED" } else { "complete" });
    assert_eq!(unread, usize::from(shared));
}

#[test]
fn stop_before_resume() {
    exercise(true, false)
}
#[test]
fn stop_before_resume_with_committed_output() {
    exercise(true, true)
}
#[test]
fn unrelated_stop_before_resume() {
    exercise(false, false)
}
#[test]
fn unrelated_stop_before_resume_with_committed_output() {
    exercise(false, true)
}

#[test]
fn a_poll_already_entered_cannot_be_preempted_by_cancellation() {
    let parent = CancellationToken::new();
    let acted = AtomicUsize::new(0);
    let observed = &acted;
    let call = Invocation::new(
        InvocationLimits::default(),
        parent.clone(),
        |_io, local| async move {
            parent.cancel();
            assert!(local.is_cancelled());
            observed.fetch_add(1, SeqCst);
            Ok(())
        },
    )
    .unwrap();
    let (_input, mut output) = call.split();
    assert!(
        matches!(poll(pin!(output.next())),Poll::Ready(Some(OutputEvent::Error(error))) if error.code()=="ERR_CANCELLED")
    );
    assert_eq!(acted.load(SeqCst), 1);
    assert!(matches!(poll(pin!(output.next())), Poll::Ready(None)));
}
