#!/usr/bin/env python3
"""Deliberate faults in the adapter. Each is put in, every test that guards against it must
run and fail, and the file is put back. The tests run once without a fault before that: one
that does not pass then proves nothing, so its faults are not tried and count as not proven.

    python3 faults.py [NAME ...]        all of them, or only those named

Ends with 0 only if every fault was caught.
"""
import functools
import re
import subprocess
import sys
from pathlib import Path
from typing import NamedTuple

ADAPTER = Path(__file__).resolve().parent
LIMIT = 300  # seconds for building and running one test


class Fault(NamedTuple):
    name: str
    target: list[str]  # the test target, as cargo takes it
    test: str  # the test that must fail, or several with spaces between: all of them must
    file: str
    text: str  # must occur exactly once
    faulty: str
    also: tuple[tuple[str, str], ...] = ()  # more edits of the file, each as text and faulty


# An input the caller gave up ends as one that is complete. Ending the request alone sends
# END_STREAM and then, because the answer is dropped too, a reset with CANCEL (recorded by
# tests/given_up.rs). The peers of the other tests see only the reset then, since h2 lets it
# hide the end before it. Here the answer outlives the call, and the end is all there is.
OPENED = """    let call = grpc.streaming(request, target.path.clone(), WireCodec);
    let mut responses = match shared.within(deadline, call).await {
        Ok(Ok(response)) => {
            target.adapter.headers(response.metadata().as_ref());
            response.into_inner()
"""
LOOKS_COMPLETE = (
    'src/call.rs',
    'return Poll::Ready(Some(Outgoing::Abort));',
    'return Poll::Ready(None);',
    (
        (
            OPENED,
            """    let call = grpc.streaming(request, target.path.clone(), WireCodec);
    let mut call = std::mem::ManuallyDrop::new(Box::pin(call));
    let mut responses = match shared.within(deadline, call.as_mut()).await {
        Ok(Ok(response)) => {
            target.adapter.headers(response.metadata().as_ref());
            std::mem::ManuallyDrop::new(response.into_inner())
""",
        ),
    ),
)
# Every test that sees a server's side of an input the caller gave up.
GIVEN_UP = ['--test', 'bounds', '--test', 'loopback', '--test', 'server_first']
GIVEN_UP_TESTS = ' '.join(
    [
        'an_over_bound_later_input_is_not_sent_and_cancels_the_rpc',
        'cancel_after_reply_cancels_the_rpc',
        'dropping_unclosed_input_cancels_rather_than_half_closes',
        'later_input_that_does_not_unmarshal_cancels_the_rpc',
        'a_bad_first_value_before_response_headers_cancels_once_and_resets',
        'a_bad_first_value_before_the_greeting_cancels_once_and_resets',
        'after_demand_a_bad_value_cancels_once_and_resets',
        'authorized_start_opens_nothing_until_output_demand',
        'half_close_and_cancellation_around_demand',
    ]
)

FAULTS = [
    # tonic's own code is reported as if the server had sent it
    Fault(
        'tonics-status',
        ['--test', 'outcomes'],
        'an_end_the_server_gave_no_status_for_is_never_shown_as_one',
        'src/call.rs',
        '        Ok(Err(_)) => return ended(observed.failure(0)),',
        '        Ok(Err(status)) => return Event::Failed(Failure::Status { code: status.code(), message: None }),',
    ),
    # any HTTP error is read as UNIMPLEMENTED, or none is
    Fault(
        'http-falls-back',
        ['--test', 'outcomes'],
        'an_end_without_a_status_is_never_a_version_signal',
        'src/reflect.rs',
        'NoStatus::NotGrpc { http_status: 404 }',
        'NoStatus::NotGrpc { .. }',
    ),
    Fault(
        '404-ends',
        ['--test', 'outcomes'],
        'v1alpha_is_asked_when_the_server_says_it_does_not_implement_v1',
        'src/reflect.rs',
        'NoStatus::NotGrpc { http_status: 404 }',
        'NoStatus::NotGrpc { http_status: 599 }',
    ),
    Fault(
        'words-are-a-status',
        ['--test', 'outcomes'],
        'an_end_the_server_gave_no_status_for_is_never_shown_as_one',
        'src/bound.rs',
        '        return None;\n    }\n    let number',
        '        return Some(Code::Unknown);\n    }\n    let number',
    ),
    Fault(
        'port-0',
        ['--test', 'loopback'],
        'locations_outside_the_three_dial_forms_are_refused',
        'src/address.rs',
        '            .filter(|port| *port != 0)\n',
        '',
    ),
    # an answer this side cannot read counts as UNIMPLEMENTED, as tonic words it
    Fault(
        'gzip-falls-back',
        ['--test', 'outcomes'],
        'v1alpha_is_asked_when_the_server_says_it_does_not_implement_v1',
        'src/reflect.rs',
        '        End::Compressed => ReflectionFailure::Protocol("an answer is compressed"),',
        '        End::Compressed => return Stopped::Unimplemented,',
    ),
    # tonic gets to see details, message and encoding
    Fault(
        'unread-is-read',
        ['--test', 'outcomes'],
        'a_servers_status_keeps_its_code_and_message_and_withholds_the_response',
        'src/bound.rs',
        '        for name in UNREAD {',
        '        for name in ["x-none"; UNREAD.len()] {',
    ),
    # a single response is handed over before the final status
    Fault(
        'not-withheld',
        ['--test', 'outcomes'],
        'a_servers_status_keeps_its_code_and_message_and_withholds_the_response',
        'src/call.rs',
        'if !single || end != End::Completed {',
        'if !single {',
    ),
    # tonic skips a body that is over from the start, and nobody sees that it is
    Fault(
        'empty-end-unseen',
        ['--test', 'outcomes'],
        'an_end_the_server_gave_no_status_for_is_never_shown_as_one',
        'src/bound.rs',
        '    // `is_end_stream` is not passed on',
        '    fn is_end_stream(&self) -> bool {\n        self.body.is_end_stream()\n    }\n    // `is_end_stream` is not passed on',
    ),
    # a status in headers that end nothing is taken for the outcome: a failed call is a success
    Fault(
        'early-status-decides',
        ['--test', 'outcomes'],
        'a_servers_status_keeps_its_code_and_message_and_withholds_the_response',
        'src/bound.rs',
        '            .filter(|_| last)\n',
        '',
    ),
    # the same in reflection: v1alpha is asked although the server refused
    Fault(
        'early-status-picks-a-version',
        ['--test', 'outcomes'],
        'v1alpha_is_asked_when_the_server_says_it_does_not_implement_v1',
        'src/bound.rs',
        '            .filter(|_| last)\n',
        '',
    ),
    # a compressed response decides before the status
    Fault(
        'compressed-decides',
        ['--test', 'outcomes'],
        'a_response_this_side_cannot_read_is_its_own_failure',
        'src/bound.rs',
        '                    self.unread(None);\n                    self.withheld = self.single;',
        '                    self.unread(None);',
    ),
    # an answer that arrived in time is lost to a caller who reads it later
    Fault(
        'late-reader-loses',
        ['--test', 'outcomes'],
        'an_answer_complete_before_the_deadline_stands_when_read_after_it',
        'src/call.rs',
        'if size > UNREAD {',
        'if size > 0 {',
    ),
    Fault(
        'received-values-lost',
        ['--test', 'outcomes'],
        'an_answer_complete_before_the_deadline_stands_when_read_after_it',
        'src/call.rs',
        'Poll::Pending => return (rest, None),',
        'Poll::Pending => return (Vec::new(), None),',
    ),
    Fault(
        'half-a-message',
        ['--test', 'outcomes'],
        'a_response_this_side_cannot_read_is_its_own_failure',
        'src/bound.rs',
        '            self.observed.lock().broken = true;\n        }\n    }',
        '        }\n    }',
    ),
    # a limit of this side's library is blamed on the server
    Fault(
        'own-limit-is-the-servers',
        ['--test', 'tiny_frames'],
        'the_adapter_says_why_such_a_call_is_lost',
        'src/bound.rs',
        'Some(Reason::ENHANCE_YOUR_CALM) if error.is_library()',
        'Some(Reason::ENHANCE_YOUR_CALM) if false',
    ),
    # a call given up looks like an error of this side's
    Fault(
        'given-up-is-an-error',
        ['--test', 'input_ends'],
        'a_silent_server_does_not_hold_a_call_its_input_has_ended',
        'src/connect.rs',
        'h2::Reason::CANCEL',
        'h2::Reason::INTERNAL_ERROR',
    ),
    # the same, for every end of an open input
    Fault(
        'given-up-with-another-code',
        GIVEN_UP,
        GIVEN_UP_TESTS,
        'src/connect.rs',
        'h2::Reason::CANCEL',
        'h2::Reason::INTERNAL_ERROR',
    ),
    # an input that was given up looks complete
    Fault(
        'given-up-looks-complete',
        GIVEN_UP,
        GIVEN_UP_TESTS,
        *LOOKS_COMPLETE,
    ),
    # the same as frames
    Fault(
        'given-up-is-finished-on-the-wire',
        ['--test', 'given_up'],
        'a_call_given_up_is_one_reset_on_the_wire_and_never_a_finished_input '
        'a_call_given_up_is_never_a_finished_input_on_several_threads_either',
        *LOOKS_COMPLETE,
    ),
    # the request alone ends, which only the frames show
    Fault(
        'open-input-is-finished',
        ['--test', 'given_up'],
        'a_call_given_up_is_one_reset_on_the_wire_and_never_a_finished_input '
        'a_call_given_up_is_never_a_finished_input_on_several_threads_either '
        'an_answer_does_not_finish_an_input_that_is_still_open',
        'src/call.rs',
        'return Poll::Ready(Some(Outgoing::Abort));',
        'return Poll::Ready(None);',
    ),
    # the host's own answer to where a destination is reached
    Fault(
        'address-asked-for-names-only',
        ['--test', 'tls'],
        'a_host_can_say_where_a_destination_is_reached',
        'src/connect.rs',
        'if let Some(address_of) = &self.addresses {',
        'if let (Some(address_of), Host::Dns(_)) = (&self.addresses, self.to.host()) {',
    ),
    Fault(
        'unknown-address-looked-up',
        ['--test', 'tls'],
        'a_destination_the_host_has_no_address_for_is_not_looked_up',
        'src/connect.rs',
        'if let Some(address_of) = &self.addresses {',
        'if let Some(address_of) = (self.addresses.as_ref()).filter(|at| at(&self.to).is_some()) {',
    ),
    # an import the server does not give refuses every method, or ends the search
    Fault(
        'absent-import-refuses',
        ['--test', 'reflection'],
        'an_import_the_server_does_not_give_counts_only_where_it_is_needed',
        'src/reflect.rs',
        '                self.absent.insert(name);\n',
        '                return Err(ReflectionFailure::Protocol("an import is missing").into());\n',
    ),
    # a name that no import leads to is not asked for
    Fault(
        'name-not-asked-for',
        ['--test', 'reflection'],
        'a_type_is_found_by_name_and_asked_for_where_no_import_leads_to_it',
        'src/reflect.rs',
        '        while let Some(undeclared) = names.undeclared() {',
        '        while let Some(undeclared) = names.undeclared().filter(|_| false) {',
    ),
    # what an answer needs in turn is not followed
    Fault(
        'names-followed-once',
        ['--test', 'reflection'],
        'a_type_is_found_by_name_and_asked_for_where_no_import_leads_to_it',
        'src/named.rs',
        '                self.pending.extend(types.iter().cloned());\n                self.followed',
        '                self.followed',
    ),
    # only the outermost full name is asked for, or only the innermost
    Fault(
        'one-meaning',
        ['--lib'],
        'a_relative_name_can_mean_one_in_each_scope_around_it',
        'src/named.rs',
        '.take(if full { 1 } else { usize::MAX })',
        '.take(1)',
    ),
    # a selector written as descriptors write names is only not found
    Fault(
        'dotted-selector-is-unknown',
        ['--test', 'loopback'],
        'unknown_or_malformed_selectors_are_refused',
        'src/descriptor.rs',
        "                && !service.starts_with('.')\n",
        '',
    ),
    # what a server's files get wrong is held against the source's data
    Fault(
        'reflected-defect-is-the-sources',
        ['--lib'],
        'a_name_a_server_declares_twice_is_no_fault_of_the_source',
        'src/reflect.rs',
        'ResolveError::Descriptor(why) => ReflectionFailure::Descriptor(why).into(),',
        'ResolveError::Descriptor(why) => ResolveError::Descriptor(why),',
    ),
    Fault(
        'ended-stream-is-asked-again',
        ['--test', 'reflection'],
        'an_import_the_server_does_not_give_counts_only_where_it_is_needed',
        'src/reflect.rs',
        '| ReflectionFailure::Protocol(_),\n            ))) => session.stream = None,',
        '| ReflectionFailure::Protocol(_),\n            ))) => {}',
    ),
    # a limit of this host's evaluator reads like a wrong value of the caller's
    Fault(
        'evaluator-limit-is-the-callers',
        ['--test', 'adaptation'],
        'an_evaluation_without_end_is_stopped_and_fails',
        'src/error.rs',
        'matches!(why, EvaluationError::Limit | EvaluationError::Unsupported)',
        'false && matches!(why, EvaluationError::Limit)',
    ),
    # a type nothing declares reads like something the kind leaves out
    Fault(
        'undeclared-is-excluded',
        ['--test', 'loopback'],
        'a_type_nothing_declares_refuses_only_the_binding_that_needs_it',
        'src/editions.rs',
        'Some((Class::Unusable, why))',
        'Some((Class::Excluded, why))',
    ),
    # the connection outlives its call
    Fault(
        'connection-kept',
        ['--test', 'connection'],
        'a_call_that_ends_leaves_no_connection_whatever_ends_it',
        'src/call.rs',
        '    let left = deadline.saturating_duration_since(Instant::now());',
        '    let connection = std::mem::ManuallyDrop::new(connection);\n    let left = deadline.saturating_duration_since(Instant::now());',
    ),
    Fault(
        'no-linger-end',
        ['--test', 'sockets'],
        'a_peer_that_stops_reading_cannot_keep_the_socket_of_a_cancelled_call',
        'src/connect.rs',
        'tokio::time::sleep(LINGER).await;',
        'std::future::pending::<()>().await;',
    ),
    Fault(
        'an-end-is-an-answer',
        ['--test', 'lookup'],
        'a_lookup_that_fails_is_told_apart_from_the_call',
        'src/reflect.rs',
        'Some(Err(_)) => return Err(ended(',
        'Some(Err(status)) if status.code() == Code::NotFound => return Ok(Answer::NotFound),\n'
        '            Some(Err(_)) => return Err(ended(',
    ),
    Fault(
        'asks-every-time',
        ['--test', 'lookup'],
        'a_type_the_server_does_not_have_cannot_be_sent',
        'src/lookup.rs',
        '            asked.extend(missing);\n',
        '',
    ),
    Fault(
        'input-not-searched',
        ['--test', 'lookup'],
        'a_type_an_input_names_is_asked_for_once',
        'src/lookup.rs',
        '    let mut pending = vec![(Slot::One(root.clone()), value.view())];',
        "    let mut pending = Vec::<(Slot, JsonRef<'_>)>::new();\n    let _ = (root, value);",
    ),
    Fault(
        'response-not-searched',
        ['--test', 'lookup'],
        'a_type_only_a_response_names_is_asked_for',
        'src/lookup.rs',
        '    let mut pending = vec![(root.clone(), wire.clone())];',
        '    let mut pending = Vec::<(MessageDescriptor, Bytes)>::new();\n    let _ = (root, wire);',
    ),
    Fault(
        'range-not-checked',
        ['--test', 'lookup'],
        'a_number_nobody_declares_is_left_out',
        'src/lookup.rs',
        '(descriptor.extension_ranges()).any(|range| range.contains(&number))',
        'number > 0',
    ),
    Fault(
        'lookup-outlives-call',
        ['--test', 'lookup'],
        'a_server_that_does_not_answer_holds_neither_the_call_nor_a_connection',
        'src/call.rs',
        '() = self.shared.over() => return Err(SendError::Ended),',
        '() = std::future::pending::<()>() => return Err(SendError::Ended),',
    ),
    Fault(
        '32-files',
        ['--test', 'reflection'],
        'a_large_schema_resolves_one_file_at_a_time',
        'src/reflect.rs',
        'const MAX_FILES: usize = 4096;',
        'const MAX_FILES: usize = 32;',
    ),
    Fault(
        'bare-target-accepted',
        ['--lib'],
        'a_replaced_target_keeps_the_tls_its_source_requires',
        'src/host.rs',
        'if target.scheme().is_none() {',
        'if false {',
    ),
    Fault(
        'target-in-the-clear',
        ['--test', 'tls'],
        'a_replaced_target_is_reached_over_the_tls_its_source_requires',
        'src/host.rs',
        'if !grant.tls.elects() => {',
        'if false => {',
    ),
    Fault(
        'elected-target-refused',
        ['--test', 'tls'],
        'a_replaced_target_is_reached_over_the_tls_its_source_requires',
        'src/host.rs',
        'if !grant.tls.elects() => {',
        'if true => {',
    ),
    Fault(
        'ca-elects',
        ['--lib'],
        'a_ca_elects_nothing',
        'src/tls.rs',
        'self.elected || ',
        'self.elected || self.roots.is_some() || ',
    ),
    Fault(
        'underscore-refused',
        ['--test', 'loopback'],
        'a_host_name_may_hold_an_underscore',
        'src/address.rs',
        "b'-' | b'_'",
        "b'-'",
    ),
    Fault(
        'instant-renewed',
        ['--test', 'attempt'],
        'one_instant_bounds_a_separate_resolution_and_call',
        'src/resolve.rs',
        'self.authorize_within(grant, Budget::Until(deadline))',
        'self.authorize_within(grant, Budget::Until(deadline + grant.deadline))',
    ),
    Fault(
        'instant-forgotten',
        ['--test', 'attempt'],
        'one_instant_bounds_a_separate_resolution_and_call',
        'src/resolve.rs',
        'let deadline = deadline.unwrap_or_else(|| Instant::now() + allowed);',
        'let _ = deadline;\n                    let deadline = Instant::now() + allowed;',
    ),
    Fault(
        'spent-is-local',
        ['--test', 'attempt'],
        'a_spent_attempt_is_never_dispatched_and_never_extended',
        'src/call.rs',
        'shared.finish(refused(Refusal::DeadlineElapsed))',
        'shared.finish(local(LocalFailure::DeadlineElapsed))',
    ),
    Fault(
        'stalled-is-local',
        ['--test', 'connection'],
        'a_call_that_ends_leaves_no_connection_whatever_ends_it',
        'src/call.rs',
        'LocalFailure::DeadlineElapsed => Refusal::DeadlineElapsed,\n',
        '',
    ),
    # an input that ends the call takes values, or the server's end, from the caller
    Fault(
        'input-end-aborts',
        ['--test', 'input_ends'],
        'values_of_an_incomplete_answer_stand_and_nothing_more_is_waited_for',
        'src/call.rs',
        'self.given_up.send_replace(Some(reason));',
        'self.cancel(reason);',
    ),
    Fault(
        'reset-before-reading',
        ['--test', 'input_ends'],
        'values_of_an_incomplete_answer_stand_and_nothing_more_is_waited_for',
        'src/call.rs',
        'self.given_up.send_replace(Some(reason));',
        'self.stop_request();\n        self.given_up.send_replace(Some(reason));',
    ),
    Fault(
        'input-end-outranks-server',
        ['--test', 'input_ends'],
        'a_complete_answer_stands_when_the_input_then_ends_the_call',
        'src/call.rs',
        '            match end {\n                Some(end) => end,\n                None => return local(reason),',
        '            match end.filter(|_| false) {\n                Some(end) => end,\n                None => return local(reason),',
    ),
    Fault(
        'input-end-waits',
        ['--test', 'input_ends'],
        'a_silent_server_does_not_hold_a_call_its_input_has_ended',
        'src/call.rs',
        'reason = self.given_up() => Err(reason),',
        'reason = std::future::pending() => Err(reason),',
    ),
    Fault(
        'drop-half-closes',
        ['--lib'],
        'only_a_closed_input_ends_the_request',
        'src/call.rs',
        'Poll::Ready(None) => Poll::Pending,',
        'Poll::Ready(None) => Poll::Ready(None),',
    ),
    Fault(
        'unopened-is-local',
        ['--test', 'input_ends'],
        'a_value_that_cannot_be_sent_refuses_a_call_that_is_not_open_yet',
        'src/call.rs',
        '        LocalFailure::InputRejected(error) => Refusal::Input(error),\n',
        '',
    ),
    # the binding's `input` and `output`
    Fault(
        'input-expression-ignored',
        ['--test', 'adaptation'],
        'the_kinds_rows_hold',
        'src/adapt.rs',
        'Input::Expression(text) => self.evaluate("input", text, value, None),',
        'Input::Expression(_) => Ok(value.cloned()),',
    ),
    Fault(
        'output-expression-ignored',
        ['--test', 'adaptation'],
        'the_kinds_rows_hold',
        'src/adapt.rs',
        'Some(text) => self.evaluate("output", text, Some(&value), self.metadata.as_ref()),',
        'Some(_) => Ok(Some(value)),',
    ),
    # the first message stands for the whole stream
    Fault(
        'one-evaluation-for-a-stream',
        ['--test', 'adaptation'],
        'the_kinds_rows_hold',
        'src/call.rs',
        '            Ok(Ok(Some(value))) => value,',
        '            Ok(Ok(Some(_))) if received > 1 => continue,\n            Ok(Ok(Some(value))) => value,',
    ),
    # a stream is held back until all of it is here
    Fault(
        'stream-collected',
        ['--test', 'adaptation'],
        'a_slow_reader_still_slows_the_server',
        'src/call.rs',
        'const OUTPUT_BUFFER: usize = 1;',
        'const OUTPUT_BUFFER: usize = 1 << 20;',
    ),
    Fault(
        'map-member-lost',
        ['--test', 'adaptation'],
        'the_kinds_rows_hold',
        'src/adapt.rs',
        'object.extend(supplied.map(|supplied| (name, supplied)));',
        'object.extend(supplied.filter(|_| object.is_empty()).map(|supplied| (name, supplied)));',
    ),
    Fault(
        'taken-member-stays-in-the-rest',
        ['--test', 'adaptation'],
        'the_kinds_rows_hold',
        'src/adapt.rs',
        '                        rest.remove(taken.as_str());',
        '                        let _ = taken;',
    ),
    Fault(
        'map-not-judged',
        ['--test', 'adaptation'],
        'the_kinds_rows_hold',
        'src/resolve.rs',
        '        adaptation.fits(&method.input())?;\n',
        '',
    ),
    # the pool holds a second field of one JSON name under another
    Fault(
        'shared-json-name-missed',
        ['--test', 'adaptation'],
        'the_kinds_rows_hold',
        'src/adapt.rs',
        'editions::json_name(field).0 == slot',
        'field.json_name() == slot',
    ),
    Fault(
        'two-slots-one-field',
        ['--test', 'adaptation'],
        'the_kinds_rows_hold',
        'src/adapt.rs',
        'if !taken.insert(number(request, slot).map_err(ResolveError::Slot)?) {',
        'if taken.insert(number(request, slot).map_err(ResolveError::Slot)?) && false {',
    ),
    Fault(
        'extension-slot-not-asked-for',
        ['--test', 'lookup'],
        'an_extension_a_member_map_names_is_asked_for_before_the_map_is_judged',
        'src/resolve.rs',
        '        lookup.complete(&request, deadline, needs).await?;',
        '        let _ = (request, deadline, needs);',
    ),
    Fault(
        'input-failure-swallowed',
        ['--test', 'adaptation'],
        'the_kinds_rows_hold',
        'src/adapt.rs',
        'Input::Expression(text) => self.evaluate("input", text, value, None),',
        'Input::Expression(text) => Ok(self.evaluate("input", text, value, None).unwrap_or(None)),',
    ),
    Fault(
        'output-failure-swallowed',
        ['--test', 'adaptation'],
        'the_kinds_rows_hold',
        'src/adapt.rs',
        'Some(text) => self.evaluate("output", text, Some(&value), self.metadata.as_ref()),',
        'Some(text) => Ok(self.evaluate("output", text, Some(&value), self.metadata.as_ref()).unwrap_or(None)),',
    ),
    # the check before the transport is settled sees the caller's value, not the adapted one
    Fault(
        'early-check-unadapted',
        ['--test', 'adaptation'],
        'an_input_is_judged_before_the_transport_is_settled',
        'src/call.rs',
        '    let value = adapter.input(input).map_err(Refusal::Input)?;\n    let lookup',
        '    let value = (adapter.input(None).ok().and(input)).map(std::borrow::Cow::Borrowed);\n    let lookup',
    ),
    # P-73: `$metadata` is for `output` alone, and P-71 says what is in it
    Fault(
        'metadata-withheld',
        ['--test', 'adaptation'],
        'the_kinds_rows_hold',
        'src/adapt.rs',
        'Some(text) => self.evaluate("output", text, Some(&value), self.metadata.as_ref()),',
        'Some(text) => self.evaluate("output", text, Some(&value), None),',
    ),
    Fault(
        'protocol-headers-shown',
        ['--test', 'adaptation'],
        'the_kinds_rows_hold',
        'src/adapt.rs',
        '.filter(|name| host::check_key(name.as_str(), is_binary(name)).is_ok())',
        '.filter(|name| host::check_key(name.as_str(), is_binary(name)).is_ok() || !is_binary(name))',
    ),
    Fault(
        'joined-binary-not-split',
        ['--test', 'adaptation'],
        'the_kinds_rows_hold',
        'src/adapt.rs',
        "(text.split(','))",
        'std::iter::once(text)',
    ),
    Fault(
        'expression-not-checked',
        ['--test', 'adaptation'],
        'an_expression_the_host_cannot_evaluate_is_refused_before_anything_is_dialed',
        'src/adapt.rs',
        '            (evaluator.check(text)).map_err(|why| Refusal::Expression { member, why })?;',
        '            let _ = (evaluator, member);',
    ),
    Fault(
        'transport-first',
        ['--test', 'adaptation'],
        'an_expression_the_host_cannot_evaluate_is_refused_before_anything_is_dialed',
        'src/resolve.rs',
        '    adaptation.ready(grant).map_err(ResolveError::Refused)?;\n',
        '    let _early = Reflection::authorize(&location, &selector, grant)?;\n'
        '    adaptation.ready(grant).map_err(ResolveError::Refused)?;\n',
    ),
    Fault(
        'silent-stream-outlives-its-time',
        ['--test', 'adaptation'],
        'an_endless_stream_without_a_value_ends_at_the_deadline_or_when_cancelled',
        'src/call.rs',
        '            Ok(Ok(None)) => continue,',
        '            Ok(Ok(None)) => { while let Ok(Some(_)) = responses.message().await {} continue; }',
    ),
    Fault(
        'reflected-features-lost',
        ['--lib'],
        'a_reflected_schema_is_the_one_the_same_content_gives',
        'src/reflect.rs',
        '        let name = file.name().to_owned();\n        if name.is_empty() {',
        '        let mut file = file;\n        file.options = None;\n'
        '        let name = file.name().to_owned();\n        if name.is_empty() {',
    ),
    Fault(
        'no-value-unchecked',
        ['--test', 'editions'],
        'no_value_is_refused_where_an_empty_message_is_not_valid',
        'src/call.rs',
        'None => protojson::no_input(request),',
        'None => Ok(DynamicMessage::new(request.clone())),',
    ),
    Fault(
        'name-does-not-elect',
        ['--lib'],
        'a_name_to_verify_elects_tls',
        'src/tls.rs',
        ' || self.name.is_some()',
        '',
    ),
    Fault(
        'space-kept',
        ['--lib'],
        'a_metadata_value_that_might_not_arrive_as_given_is_refused',
        'src/host.rs',
        "            || value.starts_with(' ')\n",
        '',
    ),
    # a failed TLS handshake is followed by plaintext
    Fault(
        'downgrade',
        ['--test', 'tls'],
        'a_plaintext_peer_is_never_answered_in_plaintext',
        'src/connect.rs',
        '                let stream = TlsConnector::from(tls.config.clone())\n                    .connect(tls.name.clone(), tcp)\n                    .await\n                    .map_err(|error| tls_failure(&error))?;',
        '                let Ok(stream) = TlsConnector::from(tls.config.clone())\n                    .connect(tls.name.clone(), tcp)\n                    .await\n                else {\n                    return handshake(reach(self.addresses().await?).await?).await;\n                };',
    ),
    Fault(
        'no-alpn-check',
        ['--test', 'tls'],
        'a_verified_peer_that_does_not_select_h2_is_sent_nothing',
        'src/connect.rs',
        'stream.get_ref().1.alpn_protocol() != Some(H2)',
        'stream.get_ref().1.alpn_protocol() == Some(b"never")',
    ),
    # the granted name to verify is ignored
    Fault(
        'name-ignored',
        ['--test', 'tls'],
        'a_certificate_for_another_name_ends_in_the_handshake',
        'src/tls.rs',
        'match (&self.name, host) {',
        "match (&None::<ServerName<'static>>, host) {",
    ),
    Fault(
        'identity-ignored',
        ['--test', 'tls'],
        'a_client_identity_reaches_the_server_that_asks_for_one',
        'src/tls.rs',
        'let mut config = match &self.identity {',
        'let mut config = match &None::<Arc<CertifiedKey>> {',
    ),
    # the authority is not what the location says
    Fault(
        'authority',
        ['--test', 'tls'],
        'a_name_is_looked_up_verified_and_sent_as_the_authority',
        'src/connect.rs',
        'format!("{scheme}://{}", self.to)',
        'format!("{scheme}://{}", self.to).to_ascii_lowercase()',
    ),
    Fault(
        'first-address-only',
        ['--test', 'tls'],
        'a_name_is_looked_up_verified_and_sent_as_the_authority',
        'src/connect.rs',
        'let mut waiting = addresses.into_iter();',
        'let mut waiting = addresses.into_iter().take(1);',
    ),
    Fault(
        'no-conflict',
        ['--test', 'tls'],
        'a_plaintext_election_beside_tls_is_refused_before_any_dial',
        'src/host.rs',
        '    if tls && grant.plaintext {',
        '    if tls && grant.plaintext && scheme.is_none() {',
    ),
    Fault(
        'text-unescaped',
        ['--lib'],
        'a_status_message_is_shown_on_one_line_bounded_and_without_acting',
        'src/error.rs',
        '            if acts(c) {',
        '            if acts(c) && SHOWN == 0 {',
    ),
    # Values and descriptors: protojson.rs, editions.rs, descriptor.rs and imports.rs.
    # a set may ask for any number of import lookups
    Fault(
        'import-work',
        ['--lib'],
        'a_set_that_would_take_too_much_work_is_not_covered',
        'src/imports.rs',
        'usize = 20_000_000',
        'usize = usize::MAX',
    ),
    # a weak mark on no import comes to name an appended one
    Fault(
        'weak-mark',
        ['--lib'],
        'a_weak_mark_past_the_end_is_refused_though_imports_are_appended',
        'src/imports.rs',
        '            check_weak_places(file)?;',
        '            let _ = check_weak_places(file);',
    ),
    # a type nothing declares is used as if it were bytes, in a method and in an Any
    Fault(
        'undeclared-used',
        ['--lib'],
        'an_undeclared_type_refuses_the_methods_that_need_it_and_no_other',
        'src/undeclared.rs',
        '                marked = true;\n',
        '',
    ),
    # a map to such a type
    Fault(
        'undeclared-in-a-map',
        ['--lib'],
        'a_message_that_names_an_undeclared_type_is_not_packed_either',
        'src/undeclared.rs',
        'marked |= self.check_message(nested, &scope) && entry;',
        'let _ = self.check_message(nested, &scope) && entry;',
    ),
    # a type declared under another path than its importer names is not found
    Fault(
        'registered-path',
        ['--lib'],
        'an_undeclared_type_refuses_the_methods_that_need_it_and_no_other',
        'src/undeclared.rs',
        '            references.used\n',
        '            BTreeSet::new()\n',
    ),
    # a field with another wire type refuses the message
    Fault(
        'wire-type',
        ['--lib'],
        'what_protobuf_does_not_know_is_passed_over',
        'src/wire.rs',
        'Some(field) if !field.takes(wire_type) => Kept::Nothing,',
        'Some(field) if !field.takes(wire_type) => Kept::Whole,',
    ),
    # an undeclared number of a closed enum replaces the one before it
    Fault(
        'undeclared-number',
        ['--lib'],
        'what_protobuf_does_not_know_is_passed_over',
        'src/wire.rs',
        'Some(field) if !field.declares(value) => {',
        'Some(field) if false && !field.declares(value) => {',
    ),
    # one JSON name on two fields refuses a set protoc allows
    Fault(
        'shared-json-name',
        ['--lib'],
        'the_kinds_own_value_rows_pass',
        'src/editions.rs',
        '        while may_share &&',
        '        while false && may_share &&',
    ),
    # an Editions field without presence sends and shows its default
    Fault(
        'implicit-presence',
        ['--lib'],
        'the_adapter_answers_as_protobuf_does',
        'src/protojson.rs',
        'if editions::implicit(&field) && is_zero(value) {',
        'if false && editions::implicit(&field) && is_zero(value) {',
    ),
    # the bundled google.protobuf files are not added
    Fault(
        'bundled-files',
        ['--lib'],
        'the_kinds_own_value_rows_pass',
        'src/descriptor.rs',
        '    add_bundled(&mut file);\n',
        '    let _ = add_bundled;\n',
    ),
    # a custom option in JSON content is an unknown member
    Fault(
        'custom-option',
        ['--test', 'cross'],
        'document_cases',
        'src/descriptor.rs',
        '    name.starts_with(\'[\')\n',
        '    false && name.starts_with(\'[\')\n',
    ),
    # an x- member of a source is refused
    Fault(
        'x-member',
        ['--test', 'cross'],
        'document_cases',
        'src/resolve.rs',
        'Some(name) if name.starts_with("x-") => {}',
        'Some(name) if name.starts_with("x-?") => {}',
    ),
    # a number a closed enum does not declare is sent
    Fault(
        'closed-enum',
        ['--lib'],
        'the_kinds_own_value_rows_pass',
        'src/protojson.rs',
        'if !declared && editions::closed(declaring)',
        'if false && !declared && editions::closed(declaring)',
    ),
    # null under a field's second name counts as a value
    Fault(
        'null-second-name',
        ['--lib'],
        'the_kinds_own_value_rows_pass',
        'src/protojson.rs',
        '                        && (value.kind() != JsonKind::Null || takes_null(&field))\n',
        '',
    ),
    # a message without its required field is sent and shown
    Fault(
        'required',
        ['--lib'],
        'the_kinds_own_value_rows_pass',
        'src/protojson.rs',
        '    if matches!(side, Settle::Sent | Settle::Received)\n',
        '    if false\n',
    ),
    # null for a repeated Value is a list of one null
    Fault(
        'null-list',
        ['--lib'],
        'the_adapter_answers_as_protobuf_does',
        'src/protojson.rs',
        'if value.kind() == JsonKind::Null && matches!',
        'if false && matches!',
    ),
    # 0 is no NullValue
    Fault(
        'null-value-0',
        ['--lib'],
        'the_adapter_answers_as_protobuf_does',
        'src/protojson.rs',
        '                Some(Ok(0)) if matches!',
        '                Some(Ok(0)) if false && matches!',
    ),
    # 1e2 is a map key
    Fault(
        'map-key',
        ['--lib'],
        'the_kinds_own_value_rows_pass',
        'src/protojson.rs',
        'let key = map_key_number(integral, &name).map_err',
        'let key = exact_numeral(&name).map_err',
    ),
    # an Any without a type needs one
    Fault(
        'empty-any',
        ['--lib'],
        'the_kinds_own_value_rows_pass',
        'src/protojson.rs',
        '            JsonKind::Object if self.is_empty_any() =>',
        '            JsonKind::Object if false && self.is_empty_any() =>',
    ),
    # a FieldMask path is changed on the way
    Fault(
        'mask-out',
        ['--lib'],
        'the_kinds_own_value_rows_pass',
        'src/protojson.rs',
        'mask.paths.iter().find(|path| !comes_back(path))',
        'mask.paths.iter().find(|_| false)',
    ),
    # any text between two commas is a path
    Fault(
        'mask-path',
        ['--lib'],
        'the_kinds_own_value_rows_pass',
        'src/protojson.rs',
        '!text.split(\',\').all(is_path)',
        'text.split(\',\').any(str::is_empty)',
    ),
    # digits below a nanosecond are cut off, and nanoseconds out of range become seconds
    Fault(
        'nanoseconds-in',
        ['--lib'],
        'the_adapter_answers_as_protobuf_does',
        'src/protojson.rs',
        '.count() > 9 {',
        '.count() > 99 {',
    ),
    Fault(
        'nanoseconds-out',
        ['--lib'],
        'the_adapter_answers_as_protobuf_does',
        'src/protojson.rs',
        '                if !fits.contains(&raw.nanos) {',
        '                if false && !fits.contains(&raw.nanos) {',
    ),
    # negative zero is left out of an answer, or sent with its sign
    Fault(
        'minus-zero-out',
        ['--lib'],
        'the_kinds_own_value_rows_pass',
        'src/protojson.rs',
        '            && negative_zero()\n',
        '            && false && negative_zero()\n',
    ),
    Fault(
        'minus-zero-in',
        ['--lib'],
        'the_adapter_answers_as_protobuf_does',
        'src/protojson.rs',
        'if zero { "0" } else { token }',
        'if false && zero { "0" } else { token }',
    ),
]


@functools.cache
def clean(target: tuple[str, ...]) -> str:
    """What the tests of a target say without a fault."""
    command = ["cargo", "test", "--locked", "--no-fail-fast", *target]
    try:
        run = subprocess.run(
            command, cwd=ADAPTER, capture_output=True, text=True, timeout=LIMIT
        )
    except subprocess.TimeoutExpired:
        print(f"{' '.join(command)}: no result after {LIMIT} s", flush=True)
        return ""
    if not re.search(r"^test result: ", run.stdout, re.MULTILINE):
        # It did not build, or ended before its tests did.
        print(*(run.stdout + run.stderr).splitlines()[-40:], sep="\n", flush=True)
    return run.stdout


def green(target: list[str], test: str) -> bool:
    """Whether the test runs and passes without a fault. Ask before a fault is put in."""
    out = clean(tuple(target))
    runs = [re.findall(rf"^test (?:\S+::)?{name} .*", out, re.MULTILINE) for name in test.split()]
    return all(lines and all(line.endswith("... ok") for line in lines) for lines in runs)


def caught(fault: Fault) -> str | None:
    """Why the fault was not caught, or None."""
    path = ADAPTER / fault.file
    original = path.read_bytes()
    text = original.decode()
    faulty = text
    for place, change in [(fault.text, fault.faulty), *fault.also]:
        if text.count(place) != 1:
            return f"{place!r} occurs {text.count(place)} times in {fault.file}"
        faulty = faulty.replace(place, change)
    try:
        path.write_text(faulty, newline="")
        names = fault.test.split()
        command = ["cargo", "test", "--locked", "--no-fail-fast", *fault.target, "--", *names]
        run = subprocess.run(
            command, cwd=ADAPTER, capture_output=True, text=True, timeout=LIMIT
        )
    except subprocess.TimeoutExpired:
        return f"no result after {LIMIT} s"
    finally:
        path.write_bytes(original)
    unmoved = [
        name
        for name in names
        if not re.search(
            rf"^test (\S+::)?{name} .*FAILED$|^    (\S+::)?{name}$", run.stdout, re.MULTILINE
        )
    ]
    if run.returncode and not unmoved:
        return None
    output = (run.stdout + run.stderr).splitlines()
    if 'could not compile' in run.stderr:
        return '\n'.join(['it does not compile, so it proves nothing', *output[-40:]])
    return "\n".join([f"{', '.join(unmoved)} did not run and fail", *output[-40:]])


def main() -> int:
    wanted = sys.argv[1:]
    unknown = {*wanted} - {fault.name for fault in FAULTS}
    if unknown:
        sys.exit(f"no such fault: {', '.join(sorted(unknown))}")
    missed = unproven = 0
    for fault in FAULTS:
        if wanted and fault.name not in wanted:
            continue
        if not green(fault.target, fault.test):
            unproven += 1
            print(f"NOT PROVEN  {fault.name}: {fault.test} does not pass without a fault", flush=True)
            continue
        why = caught(fault)
        missed += why is not None
        print(f"{'MISSED' if why else 'caught'}  {fault.name}: {why or fault.test}", flush=True)
    print(f"{missed} missed, {unproven} not proven")
    return int(missed + unproven > 0)


if __name__ == "__main__":
    sys.exit(main())
