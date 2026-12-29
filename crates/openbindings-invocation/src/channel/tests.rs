use super::*;
use std::{
    cell::Cell,
    future::pending,
    pin::pin,
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
    task::{Wake, Waker},
};

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}
fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

#[test]
fn ended_control_counts_only_accepted_inputs_not_delivered_to_the_provider() {
    for terminal in [Ok(()), Err(InvocationError::execution_failed())] {
        for deliver in [false, true] {
            let shared = Shared::new(InvocationLimits::default());
            let mut io = ProviderIo::new(shared.clone());
            let (mut input, output) =
                Invocation::from_parts(shared.clone(), pending::<Outcome>()).split();
            let control = output.control();
            assert_eq!(control.undelivered_inputs(), None);
            assert_eq!(poll(pin!(input.send(json("1")))), Poll::Ready(Ok(())));
            if deliver {
                assert!(matches!(poll(pin!(io.next())), Poll::Ready(Some(_))));
            }
            // Provider closure may release input before the terminal.
            io.close_input();
            assert_eq!(control.undelivered_inputs(), None);
            shared.settle(terminal.clone());
            assert_eq!(control.undelivered_inputs(), Some(usize::from(!deliver)));
            assert_eq!(control.outcome().unwrap().is_ok(), terminal.is_ok());
            drop(output);
            control.cancel();
            assert_eq!(control.undelivered_inputs(), Some(usize::from(!deliver)));
        }
    }
}

#[test]
fn an_untaken_value_is_discarded_once_the_provider_stops_or_succeeds() {
    for settles in [false, true] {
        let shared = Shared::new(InvocationLimits::default());
        let mut io = ProviderIo::new(shared.clone());
        let mut input = InvocationInput {
            shared: shared.clone(),
        };
        assert_eq!(poll(pin!(input.send(json("1")))), Poll::Ready(Ok(())));
        if settles {
            shared.settle(Ok(()));
        } else {
            io.close_input();
        }
        assert!(matches!(poll(pin!(io.next())), Poll::Ready(None)));
        assert_eq!(shared.state.lock().unwrap().undelivered_inputs, 1);
    }
}

#[test]
fn cancellation_counts_queued_inputs() {
    let shared = Shared::new(InvocationLimits {
        input_capacity: 2,
        ..Default::default()
    });
    let (mut input, output) = Invocation::from_parts(shared.clone(), pending::<Outcome>()).split();
    let control = output.control();
    assert_eq!(poll(pin!(input.send(json("1")))), Poll::Ready(Ok(())));
    assert_eq!(poll(pin!(input.send(json("2")))), Poll::Ready(Ok(())));
    assert!(poll(pin!(input.send(json("3")))).is_pending());
    control.cancel();
    assert_eq!(control.undelivered_inputs(), Some(2));
    assert_eq!(
        control.outcome().unwrap().unwrap_err().code(),
        "ERR_CANCELLED"
    );
    assert_eq!(
        poll(pin!(input.send(json("4")))),
        Poll::Ready(Err(WriteError::Closed))
    );
    assert_eq!(control.undelivered_inputs(), Some(2));
}

#[test]
fn a_provider_completing_after_one_receive_reports_the_second_accepted_input() {
    let call = Invocation::new(
        InvocationLimits {
            input_capacity: 2,
            ..Default::default()
        },
        CancellationToken::new(),
        |mut io, _| async move {
            let first = io.next().await.unwrap();
            io.close_input();
            io.send(first).await
        },
    )
    .unwrap();
    let (mut input, mut output) = call.split();
    let control = output.control();
    assert_eq!(poll(pin!(input.send(json("1")))), Poll::Ready(Ok(())));
    assert_eq!(poll(pin!(input.send(json("2")))), Poll::Ready(Ok(())));
    let Poll::Ready(Some(OutputEvent::Output(value))) = poll(pin!(output.next())) else {
        panic!("first output")
    };
    assert_eq!(value.text(), "1");
    assert!(matches!(
        poll(pin!(output.next())),
        Poll::Ready(Some(OutputEvent::Complete))
    ));
    assert_eq!(control.undelivered_inputs(), Some(1));
    assert!(control.outcome().unwrap().is_ok());
}

#[test]
fn only_output_drives_and_committed_values_precede_the_terminal() {
    let shared = Shared::new(InvocationLimits::default());
    let mut io = ProviderIo::new(shared.clone());
    let calls = Rc::new(Cell::new(0));
    let called = calls.clone();
    let session = Invocation::from_parts(shared, async move {
        called.set(called.get() + 1);
        let value = io.next().await.expect("one input");
        io.send(value).await?;
        Ok(())
    });
    let (mut input, mut output) = session.split();
    assert!(poll(pin!(input.send(json("9007199254740993")))).is_ready());
    assert_eq!(calls.get(), 0);
    let Poll::Ready(Some(OutputEvent::Output(value))) = poll(pin!(output.next())) else {
        panic!("output")
    };
    assert_eq!(value.text(), "9007199254740993");
    assert_eq!(calls.get(), 1);
    assert!(matches!(
        poll(pin!(output.next())),
        Poll::Ready(Some(OutputEvent::Complete))
    ));
    assert!(matches!(poll(pin!(output.next())), Poll::Ready(None)));
}

#[test]
fn caller_close_drains_but_provider_close_discards_and_notifies_once() {
    let shared = Shared::new(InvocationLimits::default());
    let (mut reader, _writer) = ProviderIo::new(shared.clone()).split();
    let (mut input, mut output) =
        Invocation::from_parts(shared.clone(), pending::<Outcome>()).split();
    assert!(poll(pin!(input.send(json("1")))).is_ready());
    input.close();
    assert!(matches!(poll(pin!(reader.next())), Poll::Ready(Some(_))));
    assert!(matches!(poll(pin!(reader.next())), Poll::Ready(None)));
    reader.close();
    reader.close();
    assert!(matches!(
        poll(pin!(output.next())),
        Poll::Ready(Some(OutputEvent::InputClosed))
    ));
    assert!(poll(pin!(output.next())).is_pending());
    shared.settle(Ok(()));
    assert!(matches!(
        poll(pin!(output.next())),
        Poll::Ready(Some(OutputEvent::Complete))
    ));
}

#[test]
fn terminal_suppresses_an_undelivered_input_closed_notification() {
    let shared = Shared::new(InvocationLimits::default());
    let (mut reader, _writer) = ProviderIo::new(shared.clone()).split();
    let (_input, mut output) = Invocation::from_parts(shared.clone(), pending::<Outcome>()).split();
    reader.close();
    shared.settle(Ok(()));
    assert!(matches!(
        poll(pin!(output.next())),
        Poll::Ready(Some(OutputEvent::Complete))
    ));
    assert!(matches!(poll(pin!(output.next())), Poll::Ready(None)));
}

#[test]
fn dropped_blocked_output_does_not_leak_into_a_later_send() {
    let shared = Shared::new(InvocationLimits {
        output_capacity: 1,
        ..Default::default()
    });
    let (_reader, mut writer) = ProviderIo::new(shared.clone()).split();
    let (_input, mut output) = Invocation::from_parts(shared.clone(), pending::<Outcome>()).split();
    assert!(matches!(
        poll(pin!(writer.send(json("1")))),
        Poll::Ready(Ok(()))
    ));
    assert!(poll(pin!(writer.send(json("2")))).is_pending());
    assert!(
        matches!(poll(pin!(output.next())), Poll::Ready(Some(OutputEvent::Output(v))) if v.text()=="1")
    );
    assert!(matches!(
        poll(pin!(writer.send(json("3")))),
        Poll::Ready(Ok(()))
    ));
    assert!(
        matches!(poll(pin!(output.next())), Poll::Ready(Some(OutputEvent::Output(v))) if v.text()=="3")
    );
    assert!(poll(pin!(output.next())).is_pending());
}
#[test]
fn cancelled_input_read_preserves_delivery_but_owner_close_discards_queued_values() {
    let shared = Shared::new(InvocationLimits::default());
    let (mut reader, _writer) = ProviderIo::new(shared.clone()).split();
    let mut input = InvocationInput {
        shared: shared.clone(),
    };
    assert!(poll(pin!(reader.next())).is_pending());
    assert!(poll(pin!(input.send(json("1")))).is_ready());
    assert!(matches!(poll(pin!(reader.next())), Poll::Ready(Some(_))));
    assert!(poll(pin!(input.send(json("2")))).is_ready());
    reader.close();
    assert!(shared.outcome().is_none());
    assert!(matches!(poll(pin!(reader.next())), Poll::Ready(None)));
}

#[test]
fn unsuccessful_terminal_is_never_a_clean_eof_in_either_poll_context() {
    for active in [false, true] {
        let shared = Shared::new(InvocationLimits::default());
        let (mut reader, _writer) = ProviderIo::new(shared.clone()).split();
        let mut input = InvocationInput {
            shared: shared.clone(),
        };
        assert!(poll(pin!(input.send(json("1")))).is_ready());
        shared.settle(Err(InvocationError::execution_failed()));
        let _epoch = active.then(|| shared.begin_poll());
        assert!(poll(pin!(reader.next())).is_pending());
        assert!(shared.control().is_cancelled());
    }
}

#[derive(Default)]
struct Count(AtomicUsize);
impl Wake for Count {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn a_local_write_refusal_does_not_notify_the_caller_or_provider() {
    let shared = Shared::new(InvocationLimits {
        max_value_bytes: Some(1),
        ..Default::default()
    });
    let mut input = InvocationInput {
        shared: shared.clone(),
    };
    let count = Arc::new(Count::default());
    let waker = Waker::from(count.clone());
    let mut caller = Waiter::new(shared.signal.clone());
    let mut provider = Waiter::new(shared.provider_read.clone());
    caller.register(&waker);
    provider.register(&waker);
    assert_eq!(
        poll(pin!(input.send(json("10")))),
        Poll::Ready(Err(WriteError::ValueTooLarge))
    );
    assert_eq!(count.0.load(Ordering::Relaxed), 0);
    assert_eq!(poll(pin!(input.send(json("7")))), Poll::Ready(Ok(())));
    assert_eq!(count.0.load(Ordering::Relaxed), 2);
    input.close();
    count.0.store(0, Ordering::Relaxed);
    for text in ["10", "0"] {
        assert_eq!(
            poll(pin!(input.send(json(text)))),
            Poll::Ready(Err(WriteError::Closed))
        );
    }
    assert_eq!(count.0.load(Ordering::Relaxed), 0);
    assert_eq!(shared.state.lock().unwrap().undelivered_inputs, 1);
}

#[test]
fn an_empty_key_names_no_binding() {
    // An empty key after a real one keeps the real one.
    for (keys, named) in [
        (&["b"][..], Some("b")),
        (&[""], None),
        (&["b", ""], Some("b")),
        (&["a", "b"], Some("b")),
    ] {
        let call = Invocation::new(
            InvocationLimits::default(),
            CancellationToken::new(),
            |_, _| async { Ok(()) },
        )
        .unwrap();
        let call = keys
            .iter()
            .fold(call, |call, key| call.with_selected_binding((*key).into()));
        let (_input, mut output) = call.split();
        let Poll::Ready(Some(frame)) = poll(pin!(output.next_frame())) else {
            panic!("a completed attempt has a frame");
        };
        assert_eq!(frame.binding.as_deref(), named);
    }
}

/// The TypeScript package runs the same table. A public caller cannot close
/// behind its own pending send, so that row closes the shared state instead.
#[test]
fn a_full_queue_refuses_large_writes_at_once_and_releases_a_waiting_one() {
    let table: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/support/full_queue_writes.json")).unwrap();
    let cases = table["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 4);
    let answer = |result| match result {
        Poll::Pending => "waiting",
        Poll::Ready(Ok(())) => "accepted",
        Poll::Ready(Err(WriteError::Closed)) => "closed",
        Poll::Ready(Err(WriteError::ValueTooLarge)) => "too-large",
    };
    for case in cases {
        let event = case["event"].as_str().unwrap();
        let shared = Shared::new(InvocationLimits {
            input_capacity: 1,
            max_value_bytes: Some(1),
            ..Default::default()
        });
        let mut io = ProviderIo::new(shared.clone());
        let mut input = InvocationInput {
            shared: shared.clone(),
        };
        let control = InvocationControl {
            shared: shared.clone(),
        };
        assert_eq!(answer(poll(pin!(input.send(json("1"))))), "accepted");
        assert_eq!(answer(poll(pin!(input.send(json("10"))))), "too-large");
        {
            let count = Arc::new(Count::default());
            let waker = Waker::from(count.clone());
            let mut small = pin!(input.send(json("2")));
            let blocked = small.as_mut().poll(&mut Context::from_waker(&waker));
            assert_eq!(answer(blocked), "waiting", "{event}");
            assert_eq!(count.0.load(Ordering::Relaxed), 0);
            match event {
                "room" => assert!(matches!(poll(pin!(io.next())), Poll::Ready(Some(_)))),
                "caller-closes" => shared.close_input(Closer::Caller),
                "provider-closes" => io.close_input(),
                "cancelled" => control.cancel(),
                other => panic!("unknown event {other}"),
            }
            assert!(count.0.load(Ordering::Relaxed) > 0, "{event} wakes it");
            assert_eq!(answer(poll(small)), case["waiting"], "{event}");
        }
        let oversized = answer(poll(pin!(input.send(json("10")))));
        assert_eq!(oversized, case["oversized"], "{event}");
        assert_eq!(shared.state.lock().unwrap().undelivered_inputs, 1);
    }
}

#[test]
fn blocked_polls_do_not_spend_credits_or_create_a_busy_wake_loop() {
    let shared = Shared::new(InvocationLimits::default());
    let (mut reader, _writer) = ProviderIo::new(shared.clone()).split();
    let count = Arc::new(Count(AtomicUsize::new(0)));
    let waker = Waker::from(count.clone());
    let mut waiter = Waiter::new(shared.signal.clone());
    waiter.register(&waker);
    let _epoch = shared.begin_poll();
    for _ in 0..1000 {
        assert!(
            Pin::new(&mut reader)
                .poll_next(&mut Context::from_waker(&waker))
                .is_pending()
        );
    }
    assert_eq!(shared.state.lock().unwrap().credits, POLL_CREDITS);
    assert_eq!(count.0.load(Ordering::Relaxed), 0);
}

#[test]
fn ready_input_and_graceful_eof_yield_but_post_terminal_output_cleanup_resolves() {
    let shared = Shared::new(InvocationLimits::default());
    let (mut reader, mut writer) = ProviderIo::new(shared.clone()).split();
    shared.close_input(Closer::Caller);
    let epoch = shared.begin_poll();
    for _ in 0..POLL_CREDITS {
        assert!(matches!(poll(pin!(reader.next())), Poll::Ready(None)));
    }
    assert!(poll(pin!(reader.next())).is_pending());
    shared.settle(Err(InvocationError::cancelled()));
    assert!(poll(pin!(writer.send(json("1")))).is_pending());
    drop(epoch);
    assert!(matches!(
        poll(pin!(writer.send(json("1")))),
        Poll::Ready(Err(_))
    ));
    assert!(poll(pin!(reader.next())).is_pending());
}

#[test]
fn epoch_guard_clears_active_state_on_unwind() {
    let shared = Shared::new(InvocationLimits::default());
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _epoch = shared.begin_poll();
        panic!("provider panic");
    }));
    assert!(outcome.is_err());
    assert!(!shared.state.lock().unwrap().active_poll);
}

// Independent review regressions; original failing probes retained with receipts.
#[test]
fn scoped_output_read_releases_callers_waker_while_provider_stays_pending() {
    let shared = Shared::new(InvocationLimits::default());
    let mut io = ProviderIo::new(shared.clone());
    let (_input, mut output) = Invocation::from_parts(shared, async move {
        let _ = io.next().await;
        Ok(())
    })
    .split();
    let owner = Arc::new(Count::default());
    let weak = Arc::downgrade(&owner);
    let waker = Waker::from(owner);
    {
        let mut read = pin!(output.next());
        assert!(
            read.as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
        );
    }
    drop(waker);
    assert!(
        weak.upgrade().is_none(),
        "retained provider holds caller waker after scoped output read is gone"
    );
    assert!(output.shared.outcome().is_none());
}
struct PanicWake;
impl Wake for PanicWake {
    fn wake(self: Arc<Self>) {
        panic!("wake at epoch entry");
    }
    fn wake_by_ref(self: &Arc<Self>) {
        panic!("wake at epoch entry");
    }
}
#[test]
fn epoch_entry_waker_panic_clears_active_flag() {
    let shared = Shared::new(InvocationLimits::default());
    shared.state.lock().unwrap().credits = 0;
    let mut waiter = Waiter::new(shared.provider_read.clone());
    waiter.register(&Waker::from(Arc::new(PanicWake)));
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _epoch = shared.begin_poll();
        }))
        .is_err()
    );
    waiter.clear();
    assert!(
        !shared.state.lock().unwrap().active_poll,
        "epoch never constructed before external wake callback"
    );
}

#[test]
fn the_parent_token_does_not_retain_a_released_attempt() {
    let external = CancellationToken::new();
    for mode in ["unread", "active", "cancelled", "completed"] {
        let starts = Cell::new(0);
        let call = Invocation::new(InvocationLimits::default(), external.clone(), |io, _| {
            starts.set(starts.get() + 1);
            async move {
                if mode != "completed" {
                    pending::<()>().await;
                }
                drop(io);
                Ok(())
            }
        })
        .unwrap();
        let weak = Arc::downgrade(&call.output.shared);
        let (input, mut output) = call.split();
        match mode {
            "unread" => {}
            "active" => assert!(poll(pin!(output.next())).is_pending()),
            "cancelled" => output.control().cancel(),
            "completed" => assert!(matches!(
                poll(pin!(output.next())),
                Poll::Ready(Some(OutputEvent::Complete))
            )),
            _ => unreachable!(),
        }
        drop(output);
        assert!(input.is_closed());
        drop(input);
        assert!(weak.upgrade().is_none(), "parent retained {mode}");
        assert_eq!(
            starts.get(),
            usize::from(matches!(mode, "active" | "completed"))
        );
        assert!(!external.is_cancelled());
    }
}

#[test]
fn external_cancellation_leaves_an_active_committed_prefix_to_drain() {
    let external = CancellationToken::new();
    let call = Invocation::new(
        InvocationLimits {
            output_capacity: 2,
            ..Default::default()
        },
        external.clone(),
        |mut io, _| async move {
            for value in ["1", "2", "3"] {
                io.send(json(value)).await?;
            }
            Ok(())
        },
    )
    .unwrap();
    let (mut input, mut output) = call.split();
    input.close();
    assert!(
        matches!(poll(pin!(output.next())), Poll::Ready(Some(OutputEvent::Output(v))) if v.text() == "1")
    );
    assert!(output.control().outcome().is_none());
    external.cancel();
    assert!(
        matches!(poll(pin!(output.next())), Poll::Ready(Some(OutputEvent::Output(v))) if v.text() == "2")
    );
    assert!(
        matches!(poll(pin!(output.next())), Poll::Ready(Some(OutputEvent::Error(e))) if e.code() == "ERR_CANCELLED")
    );
    assert!(matches!(poll(pin!(output.next())), Poll::Ready(None)));
}

// A cancellation token notifies its waiters one at a time. A wake can
// immediately run another task, including a sibling's first output poll.
// Whichever waiter wakes first, poll a call whose relay has not run.
fn first_poll_during_wake(same_parent: bool) {
    use std::sync::{Mutex, mpsc};

    struct First<F>(usize, Arc<Mutex<Option<F>>>);
    impl<F: FnOnce(usize) + Send + 'static> Wake for First<F> {
        fn wake(self: Arc<Self>) {
            // A later wake can come from the poll itself.
            let action = self.1.lock().unwrap().take();
            if let Some(action) = action {
                action(self.0);
            }
        }
    }

    let external = CancellationToken::new();
    let parent = if same_parent {
        external.clone()
    } else {
        CancellationToken::new()
    };
    let starts = Arc::new(AtomicUsize::new(0));
    let reads = Arc::new(AtomicUsize::new(0));
    let make = || {
        let starts = starts.clone();
        let reads = reads.clone();
        Invocation::new(
            InvocationLimits::default(),
            parent.clone(),
            move |mut io, _| {
                starts.fetch_add(1, Ordering::SeqCst);
                async move {
                    assert_eq!(io.next().await.unwrap().text(), "1");
                    reads.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        )
        .unwrap()
        .split()
    };
    let (mut a, mut left) = make();
    let (mut b, mut right) = make();
    for input in [&mut a, &mut b] {
        assert_eq!(poll(pin!(input.send(json("1")))), Poll::Ready(Ok(())));
    }
    let witness = external.clone();
    let (send, receive) = mpsc::channel();
    let first = Arc::new(Mutex::new(Some(move |id: usize| {
        assert!(witness.is_cancelled());
        let output = if id == 1 { &mut right } else { &mut left };
        let first = poll(pin!(output.next()));
        let count = output.control().undelivered_inputs();
        let end = poll(pin!(output.next()));
        send.send((first, count, end)).unwrap();
    })));
    let wake = |id| Waker::from(Arc::new(First(id, first.clone())));
    // A plain caller waiter also makes the schedule work when the
    // invocations have a different parent or register on first poll.
    let mut witness = pin!(external.cancelled());
    let mut wait_a = pin!(a.closed());
    let mut wait_b = pin!(b.closed());
    assert!(
        witness
            .as_mut()
            .poll(&mut Context::from_waker(&wake(0)))
            .is_pending()
    );
    assert!(
        wait_a
            .as_mut()
            .poll(&mut Context::from_waker(&wake(1)))
            .is_pending()
    );
    assert!(
        wait_b
            .as_mut()
            .poll(&mut Context::from_waker(&wake(2)))
            .is_pending()
    );
    assert_eq!(starts.load(Ordering::SeqCst), 0);
    external.cancel();
    let (event, untaken, end) = receive.try_recv().unwrap();
    assert_eq!(
        starts.load(Ordering::SeqCst),
        usize::from(!same_parent),
        "{event:?} {untaken:?}"
    );
    assert_eq!(reads.load(Ordering::SeqCst), usize::from(!same_parent));
    assert_eq!(untaken, Some(usize::from(same_parent)));
    if same_parent {
        assert!(
            matches!(event,Poll::Ready(Some(OutputEvent::Error(error))) if error.code()=="ERR_CANCELLED")
        );
    } else {
        assert!(matches!(event, Poll::Ready(Some(OutputEvent::Complete))));
        assert!(!parent.is_cancelled());
    }
    assert!(matches!(end, Poll::Ready(None)));
}

#[test]
fn first_poll_during_parent_wake_cannot_start_work() {
    first_poll_during_wake(true);
}

#[test]
fn first_poll_during_unrelated_wake_can_start_work() {
    first_poll_during_wake(false);
}

#[test]
fn later_output_cannot_overtake_a_pending_input_closure() {
    for capacity in [1, 4] {
        let limits = InvocationLimits {
            output_capacity: capacity,
            ..InvocationLimits::default()
        };
        let call = Invocation::new(limits, CancellationToken::new(), |mut io, _| async move {
            io.send(json("1")).await?;
            io.close_input();
            io.send(json("2")).await?;
            io.close_input();
            io.send(json("3")).await?;
            pending().await
        })
        .unwrap();
        let (_input, mut output) = call.split();
        let mut read = || match poll(pin!(output.next())) {
            Poll::Ready(Some(OutputEvent::Output(value))) => Some(value.text().into_owned()),
            Poll::Ready(Some(OutputEvent::InputClosed)) => Some("closed".to_owned()),
            Poll::Pending => None,
            _ => panic!("unexpected terminal"),
        };
        assert_eq!(read().as_deref(), Some("1"));
        assert_eq!(read().as_deref(), Some("closed"));
        assert_eq!(read().as_deref(), Some("2"));
        assert_eq!(read().as_deref(), Some("3"));
        assert_eq!(read(), None);
    }
}
