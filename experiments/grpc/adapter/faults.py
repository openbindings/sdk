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
        '            End::Completed => End::Malformed,\n            end => end,\n',
        '            end => end,\n',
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
    # a call the server may have got is told to be safe to make again
    Fault(
        'sent-is-told-by-the-answer',
        ['--test', 'sent'],
        'a_call_the_server_never_answers_may_have_been_sent '
        'a_streaming_call_is_sent_when_something_opens_it',
        'src/call.rs',
        '            sent.0.store(true, Ordering::SeqCst);',
        '            let _ = sent;',
        (
            (
                '            target.adapter.headers(response.metadata().as_ref());\n',
                '            target.adapter.headers(response.metadata().as_ref());\n'
                '            target.sent.0.store(true, Ordering::SeqCst);\n',
            ),
        ),
    ),
    Fault(
        'connecting-counts-as-sent',
        ['--test', 'sent'],
        'a_call_refused_before_it_leaves_was_not_sent '
        'a_call_that_ends_while_it_connects_was_not_sent',
        'src/call.rs',
        '    let connection = match shared.within(deadline, target.dial.connect()).await {',
        '    shared.sends(&target.sent);\n'
        '    let connection = match shared.within(deadline, target.dial.connect()).await {',
    ),
    Fault(
        'given-up-is-still-sent',
        ['--lib'],
        'a_call_given_up_first_is_not_sent_any_more',
        'src/call.rs',
        '        let goes_on = state.terminal.is_none();',
        '        let goes_on = state.terminal.is_none() || !sent.may_have_been_sent();',
    ),
    # a value is taken for a call that is over
    Fault(
        'over-only-with-its-terminal',
        ['--lib'],
        'a_call_that_is_over_takes_no_value_before_its_terminal',
        'src/call.rs',
        '''    fn close(&self) {
        self.over.send_replace(true);
''',
        '''    fn close(&self) {
        self.over.send_replace(self.lock().terminal.is_some());
''',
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
        '        while let Some(undeclared) = names.undeclared()? {',
        '        while let Some(undeclared) = names.undeclared()?.filter(|_| false) {',
    ),
    # what an answer needs in turn is not followed
    Fault(
        'names-followed-once',
        ['--test', 'reflection'],
        'a_type_is_found_by_name_and_asked_for_where_no_import_leads_to_it',
        'src/named.rs',
        '                self.pending.extend(types.iter().cloned());\n                self.followed',
        '                let _ = types;\n                self.followed',
    ),
    # only the outermost full name is asked for, or only the innermost
    Fault(
        'one-meaning',
        ['--lib'],
        'a_relative_name_can_mean_one_in_each_scope_around_it',
        'src/named.rs',
        '    meanings(name, scope)\n',
        '    meanings(name, scope).take(1)\n',
    ),
    # a server's small files ask for names without end
    Fault(
        'full-names-without-end',
        ['--lib'],
        'names_that_are_too_long_together_are_not_covered',
        'src/named.rs',
        '    let left = room.checked_sub(bytes);',
        '    let left = Some(room.saturating_sub(bytes));',
    ),
    # a server's long package is repeated for every service before anybody counts
    Fault(
        'names-made-before-they-are-counted',
        ['--test', 'schema_limits'],
        'names_that_repeat_a_long_package_are_refused_before_they_are_made',
        'src/reflect.rs',
        '        self.spent.add(entries, &file)?;\n',
        '',
    ),
    # a few megabytes of empty messages become a gigabyte here
    Fault(
        'declarations-without-end',
        ['--test', 'schema_limits'],
        'more_declarations_than_a_schema_has_are_refused_before_they_are_read',
        'src/reflect.rs',
        'let entries = limits::entries(&encoded, Within::File)?;',
        'let entries = limits::entries(&encoded, Within::File).unwrap_or(0);',
    ),
    Fault(
        'content-without-end',
        ['--lib'],
        'content_has_the_same_bound',
        'src/descriptor.rs',
        '    limits::entries(&set, Within::Set)?;\n',
        '    let _ = limits::entries(&set, Within::Set);\n',
    ),
    # each file is small enough, and nobody adds them up
    Fault(
        'every-file-has-its-own-budget',
        ['--lib'],
        'the_bound_holds_for_one_file_and_for_all_of_them',
        'src/limits.rs',
        'self.entries += entries;',
        'self.entries = entries;',
    ),
    Fault(
        'a-list-is-not-counted',
        ['--lib'],
        'every_list_in_a_schema_is_counted',
        'src/limits.rs',
        '            (Self::Options, 999) => (true, Some(Self::Uninterpreted)),\n',
        '',
    ),
    # the deadline waits for a schema to be built
    Fault(
        'building-has-no-deadline',
        ['--test', 'schema_limits'],
        'a_schema_that_takes_too_long_to_build_ends_at_the_deadline',
        'src/reflect.rs',
        'match timeout_at(deadline, work).await {',
        'match Ok::<_, tokio::time::error::Elapsed>(work.await) {',
    ),
    # and so does everything else on the caller's thread
    Fault(
        'building-holds-the-thread',
        ['--test', 'schema_limits'],
        'a_schema_that_takes_too_long_to_build_ends_at_the_deadline',
        'src/reflect.rs',
        'let work = spawn_blocking(move || self.pool().map(|pool| (self, pool)));',
        'let work = async { Ok::<_, tokio::task::JoinError>(self.pool().map(|pool| (self, pool))) };',
    ),
    # comments nobody reads use up a server's 16 MiB
    Fault(
        'comments-count-for-a-call',
        ['--lib'],
        'comments_count_only_where_they_are_read',
        'src/reflect.rs',
        'limits::without_places(encoded, self.comments)',
        'limits::without_places(encoded, true)',
    ),
    # a source pull has nothing to describe operations with
    Fault(
        'comments-are-lost',
        ['--test', 'listing'],
        'the_comments_of_a_listed_service_are_kept',
        'src/reflect.rs',
        '            comments: true,\n            ..Closure::default()\n        };\n        let (mut described',
        '            comments: false,\n            ..Closure::default()\n        };\n        let (mut described',
    ),
    # what waits at the deadline is adapted at once, and the caller sees nothing meanwhile
    Fault(
        'late-values-all-at-once',
        ['--test', 'adaptation'],
        'what_arrived_before_the_deadline_is_adapted_when_it_is_taken',
        'src/call.rs',
        """        if let Some(value) = value.take()
            && events.send(Event::Output(value)).await.is_err()
        {
            return;
        }
""",
        '        early.extend(value.take());\n',
        (
            (
                '    let mut value = undelivered.value;\n',
                '    let mut value = undelivered.value;\n    let mut early = Vec::new();\n',
            ),
            (
                '    if let Some(value) = value {\n        let _ = events',
                '    for value in early.into_iter().chain(value) {\n        let _ = events',
            ),
        ),
    ),
    # a name in a server's file acts on the terminal that shows the error
    Fault(
        'schema-text-as-it-is',
        ['--test', 'schema_limits'],
        'a_name_from_a_server_is_escaped_and_cut_in_an_error',
        'src/error.rs',
        """Self::Descriptor(why) => write!(f, "the server's schema: {}", Shown(why)),""",
        """Self::Descriptor(why) => write!(f, "the server's schema: {why}"),""",
    ),
    Fault(
        'value-text-as-it-is',
        ['--lib'],
        'a_name_in_an_error_is_shown_like_a_servers_text',
        'src/error.rs',
        '        Shown(&self.message).fmt(f)\n',
        '        f.write_str(&self.message)\n',
    ),
    # a name server says where this computer is
    Fault(
        'localhost-is-looked-up',
        ['--lib'],
        'localhost_is_this_computer_and_is_not_looked_up',
        'src/connect.rs',
        'if name.eq_ignore_ascii_case("localhost") =>',
        'if false && name.eq_ignore_ascii_case("localhost") =>',
    ),
    # the server is blamed for this side's limit on metadata
    Fault(
        'own-limit-blames-the-server',
        ['--test', 'outcomes'],
        'too_much_metadata_is_told_as_this_sides_limit',
        'src/bound.rs',
        'Some(Reason::ENHANCE_YOUR_CALM) if error.is_library() => NoStatus::OwnLimit,',
        'Some(Reason::ENHANCE_YOUR_CALM) if error.is_library() => NoStatus::ConnectionLost,',
    ),
    Fault(
        'metadata-without-end',
        ['--test', 'outcomes'],
        'too_much_metadata_is_told_as_this_sides_limit',
        'src/connect.rs',
        'const MAX_METADATA: u32 = 16 * 1024;',
        'const MAX_METADATA: u32 = 16 * 1024 * 1024;',
    ),
    # an HTTP error ends the call before the status behind it
    Fault(
        'http-status-decides',
        ['--test', 'outcomes'],
        'a_servers_status_keeps_its_code_and_message_and_withholds_the_response',
        'src/bound.rs',
        '                && last\n                && let Some(why) = other\n',
        '                && let Some(why) = other\n',
    ),
    # a page before an OK is taken for messages
    Fault(
        'a-page-is-a-message',
        ['--test', 'outcomes'],
        'a_page_before_an_ok_is_no_response',
        'src/bound.rs',
        '            if !grpc {\n',
        '            if !grpc && false {\n',
    ),
    Fault(
        'a-page-is-nothing',
        ['--test', 'outcomes'],
        'a_page_before_an_ok_is_no_response',
        'src/bound.rs',
        '        if self.withheld && whole > 0 {\n',
        '        if false && self.withheld && whole > 0 {\n',
    ),
    # what is not gRPC is reported by how it ended, so HTTP 404 selects no version
    Fault(
        'http-status-is-lost',
        ['--test', 'outcomes'],
        'an_end_the_server_gave_no_status_for_is_never_shown_as_one '
        'v1alpha_is_asked_when_the_server_says_it_does_not_implement_v1',
        'src/bound.rs',
        'self.prefixes.observed.missing(self.other.unwrap_or(why));',
        'self.prefixes.observed.missing(why);',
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
        '            Class::Unusable,\n            "needs a type that nothing in the source\'s schema declares",\n',
        '            Class::Excluded,\n            "needs a type that nothing in the source\'s schema declares",\n',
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
        'extension-slot-not-asked-for',
        ['--test', 'lookup'],
        'an_extension_a_member_map_names_is_asked_for_before_the_map_is_judged',
        'src/resolve.rs',
        '        lookup.complete(&request, deadline, needs).await?;',
        '        let _ = (request, deadline, needs);',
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
        '            Ok(Ok(None)) => {\n'
        '                while let Ok(Some(_)) = responses.message().await {}\n'
        '                continue;\n            }',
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
        'localhost_is_reached_verified_and_sent_as_the_authority',
        'src/connect.rs',
        'format!("{scheme}://{}", self.to)',
        'format!("{scheme}://{}", self.to).to_ascii_lowercase()',
    ),
    Fault(
        'first-address-only',
        ['--test', 'tls'],
        'localhost_is_reached_verified_and_sent_as_the_authority',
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
        '        used.push(references.used);\n',
        '        used.push(BTreeSet::new());\n',
    ),
    # .proto text goes unread by what checks it as protoc does
    Fault(
        'text-unchecked',
        ['--lib'],
        'a_text_is_read_as_protoc_reads_it',
        'src/proto_text.rs',
        '    text_check::check(&file, &pool).map_err(|fault| places.refusal(fault))?;\n',
        '    let _ = text_check::check(&file, &pool);\n',
    ),
    # the same for what is checked before the names are looked up
    Fault(
        'text-unchecked-first',
        ['--lib'],
        'a_text_is_read_as_protoc_reads_it',
        'src/proto_text.rs',
        '    text_check::check_parsed(&parsed).map_err(|fault| places.refusal(fault))?;\n',
        '    let _ = text_check::check_parsed(&parsed);\n',
    ),
    # a file read as proto2 on the way stays proto2
    Fault(
        'text-edition-lost',
        ['--lib'],
        'a_text_is_read_as_protoc_reads_it',
        'src/proto_text.rs',
        '        set(&mut file, &[], "edition", Value::EnumNumber(edition));\n',
        '',
    ),
    # `export` and `local` are dropped
    Fault(
        'text-visibility-lost',
        ['--lib'],
        'a_text_is_read_as_protoc_reads_it',
        'src/proto_text.rs',
        '        set(&mut file, path, "visibility", Value::EnumNumber(visibility));\n',
        '        let _ = (path, visibility);\n',
    ),
    # `import option` becomes an import
    Fault(
        'text-option-import-lost',
        ['--lib'],
        'a_text_is_read_as_protoc_reads_it',
        'src/proto_text.rs',
        '    if !options_only.is_empty() {',
        '    if false && !options_only.is_empty() {',
    ),
    # the stand-in for a reserved name stays
    Fault(
        'text-reserved-name-lost',
        ['--lib'],
        'a_text_is_read_as_protoc_reads_it',
        'src/proto_text.rs',
        '                names[index] = Value::String(name.to_owned());\n',
        '                let _ = (names, index, name);\n',
    ),
    # a later edition reads like a fault of the text
    Fault(
        'text-later-edition',
        ['--lib'],
        'a_text_of_a_later_edition_is_excluded',
        'src/editions_text.rs',
        '        _ if is_later(&named) => refuse_as(\n            Class::Excluded,',
        '        _ if is_later(&named) => refuse_as(\n            Class::NotValid,',
    ),
    # an error names the place in the rewritten text
    Fault(
        'text-place-rewritten',
        ['--lib'],
        'an_error_names_the_authors_line_and_column',
        'src/proto_text.rs',
        '        at: rewritten.source(at),',
        '        at,',
    ),
    # a text may be of any size
    Fault(
        'text-size',
        ['--lib'],
        'a_text_beyond_the_bound_is_not_read',
        'src/proto_text.rs',
        '    if text.len() > MAX_BYTES {',
        '    if false && text.len() > MAX_BYTES {',
    ),
    # a short name in a set means the innermost type, in sight or not
    Fault(
        'name-out-of-sight',
        ['--lib'],
        'a_name_means_the_innermost_type_in_sight_and_then_in_the_set',
        'src/undeclared.rs',
        'in_sight.unwrap_or(0)',
        'in_sight.map_or(0, |_| 0)',
    ),
    # nothing out of sight is found by a short name
    Fault(
        'name-only-in-sight',
        ['--lib'],
        'a_name_means_the_innermost_type_in_sight_and_then_in_the_set',
        'src/undeclared.rs',
        'if found.len() < 2 {',
        'if found.is_empty() {',
        (
            (
                '        let Some((full, place)) = found.into_iter().nth(in_sight.unwrap_or(0)) else {',
                '        let Some((full, place)) = in_sight.and_then(|at| found.into_iter().nth(at)) else {',
            ),
        ),
    ),
    # a set may ask for any amount of work for short names
    Fault(
        'name-work',
        ['--lib'],
        'names_that_can_mean_too_much_are_not_covered',
        'src/undeclared.rs',
        'const MAX_WALKED: usize = 20_000_000;',
        'const MAX_WALKED: usize = usize::MAX;',
    ),
    # a bundled file the set imports stays out if the set declares one of its names
    Fault(
        'bundled-twice',
        ['--lib'],
        'a_bundled_file_a_set_imports_may_not_declare_a_name_of_the_set_again',
        'src/descriptor.rs',
        '            && (imported.contains(file.name())\n',
        '            && (false && imported.contains(file.name())\n',
    ),
    # a reserved number refuses a set
    Fault(
        'set-reserved',
        ['--lib'],
        'what_only_a_compiler_checks_does_not_refuse_a_set',
        'src/finished.rs',
        '        message.reserved_range.clear();\n',
        '',
    ),
    # a default that does not fit refuses a set
    Fault(
        'set-default',
        ['--lib'],
        'what_only_a_compiler_checks_does_not_refuse_a_set',
        'src/finished.rs',
        '            field.default_value = None;\n',
        '',
    ),
    # two enum values with one number refuse a set
    Fault(
        'set-alias',
        ['--lib'],
        'what_only_a_compiler_checks_does_not_refuse_a_set',
        'src/finished.rs',
        '.allow_alias = Some(true);',
        '.allow_alias = None;',
    ),
    # an extension outside the stated ranges refuses a set
    Fault(
        'set-range',
        ['--lib'],
        'what_only_a_compiler_checks_does_not_refuse_a_set',
        'src/finished.rs',
        'message.extension_range = fit(&message.extension_range, &fields, extensions);',
        'let _ = fit(&message.extension_range, &fields, extensions);',
    ),
    # a field without a type is a double
    Fault(
        'set-no-type',
        ['--lib'],
        'a_declaration_that_says_too_little_or_does_not_fit_refuses_the_set',
        'src/finished.rs',
        '(None, "") => return wrong("has no type"),',
        '(None, "") => None,',
    ),
    # a map entry may hold anything
    Fault(
        'set-map-entry',
        ['--lib'],
        'a_declaration_that_says_too_little_or_does_not_fit_refuses_the_set',
        'src/finished.rs',
        'options.map_entry()) && !is_entry(message) {',
        'options.map_entry()) && false && !is_entry(message) {',
    ),
    # two extensions with one number: the first is used
    Fault(
        'set-number-twice',
        ['--lib'],
        'a_number_extended_twice_refuses_the_methods_that_need_the_message',
        'src/finished.rs',
        'if (twice || taken.len() > before)',
        'if (false && twice || taken.len() > before)',
    ),
    # custom options with one number refuse who needs options
    Fault(
        'set-options-twice',
        ['--lib'],
        'a_number_extended_twice_refuses_the_methods_that_need_the_message',
        'src/finished.rs',
        'name == "FeatureSet" || name.ends_with("Options")',
        'false && name.ends_with("Options")',
    ),
    # an enum starts from its first value
    Fault(
        'enum-first-value',
        ['--lib'],
        'a_proto3_file_reads_an_enum_from_zero_wherever_zero_stands',
        'src/finished.rs',
        '            not_from_zero.insert(place);\n',
        '            let _ = place;\n',
    ),
    # many numbers against many ranges
    Fault(
        'set-compared',
        ['--lib'],
        'numbers_and_ranges_that_would_take_too_long_are_not_covered',
        'src/finished.rs',
        'usize = 20_000_000',
        'usize = usize::MAX',
    ),
    # a message set is sent as an ordinary message
    Fault(
        'set-sent',
        ['--lib'],
        'an_item_of_a_message_set_is_an_extension',
        'src/protojson.rs',
        '        wire::form_items(message)?;\n',
        '        let _ = wire::form_items;\n',
    ),
    # a received message set reads as empty
    Fault(
        'set-received',
        ['--lib'],
        'an_item_of_a_message_set_is_an_extension',
        'src/wire.rs',
        '            GROUP if number == ITEM && message.is_some_and(is_set) => {',
        '            GROUP if false && number == ITEM && message.is_some_and(is_set) => {',
    ),
    # a malformed item goes unread, as the library leaves it
    Fault(
        'set-malformed',
        ['--lib'],
        'items_in_one_another_count_towards_the_depth',
        'src/wire.rs',
        '        return Err(DynamicMessage::decode(descriptor, wire).map_or_else(\n            |error| error.to_string(),\n            |_| "an item of a message set is malformed or too deep".to_owned(),\n        ));\n',
        '        return DynamicMessage::decode(descriptor, wire).map_err(|error| error.to_string());\n',
    ),
    # an item does not count towards the depth
    Fault(
        'set-depth',
        ['--lib'],
        'items_in_one_another_count_towards_the_depth',
        'src/wire.rs',
        'declared.of_length(bytes, depth + 1)?',
        'declared.of_length(bytes, depth)?',
    ),
    # of two numbers in an item the last counts
    Fault(
        'set-last-number',
        ['--lib'],
        'the_adapter_answers_as_protobuf_does',
        'src/wire.rs',
        'number = number.or(Some(given));',
        'number = Some(given);',
    ),
    # of two messages in an item the last counts
    Fault(
        'set-last-message',
        ['--lib'],
        'the_adapter_answers_as_protobuf_does',
        'src/wire.rs',
        'message = message.or(Some(bytes(wire, &mut at)?))',
        'message = Some(bytes(wire, &mut at)?)',
    ),
    # an item above the field numbers is dropped without a trace
    Fault(
        'set-high-dropped',
        ['--lib'],
        'an_item_above_the_field_numbers_is_unknown_and_not_lost',
        'src/wire.rs',
        '        return Some(Kept::Replaced(field));\n    }\n    let held',
        '        return Some(Kept::Nothing);\n    }\n    let held',
    ),
    # a declared item above the field numbers is left out of the answer
    Fault(
        'set-high-left-out',
        ['--lib'],
        'an_item_above_the_field_numbers_is_unknown_and_not_lost',
        'src/protojson.rs',
        '.any(|field| wire::number(field).1)',
        '.any(|field| false && wire::number(field).1)',
    ),
    # a declared number above the field numbers refuses nothing
    Fault(
        'set-high-declared',
        ['--lib'],
        'an_item_above_the_field_numbers_is_unknown_and_not_lost',
        'src/finished.rs',
        '                    mark(message, HIGH_NUMBER);\n',
        '                    let _ = HIGH_NUMBER;\n',
    ),
    # a set may declare names of any length together
    Fault(
        'names-too-long',
        ['--lib'],
        'names_that_are_too_long_together_are_not_covered',
        'src/limits.rs',
        'const MAX_NAMES: usize = 64 * 1024 * 1024;',
        # Half of it, since a constant beside it is twice this one.
        'const MAX_NAMES: usize = usize::MAX / 2;',
    ),
    # a text the parser has no numbers for reads like a fault of the text
    Fault(
        'text-high-number',
        ['--lib'],
        'a_number_only_a_message_set_can_have_is_not_supported',
        'src/proto_text.rs',
        '&& rewritten.text.contains("message_set_wire_format")',
        '&& false && rewritten.text.contains("message_set_wire_format")',
    ),
    # an empty syntax goes to the library, which panics
    Fault(
        'empty-syntax',
        ['--lib'],
        'a_file_with_an_empty_syntax_is_proto2',
        'src/descriptor.rs',
        '            Some("") => file.syntax = None,\n',
        '            Some("") => {}\n',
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
        '            earlier => apart(earlier, &name),\n',
        '            _ => name,\n',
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
    # what an Any holds in `value` is not read as it is outside one
    Fault(
        'any-unchecked',
        ['--lib'],
        'a_form_of_its_own_is_read_alike_in_an_any',
        'src/protojson.rs',
        'Some(inner) if has_own_form(inner.full_name()) => {',
        'Some(inner) if inner.full_name() == ANY => {',
    ),
    # an Any with an Empty needs a `value`
    Fault(
        'empty-any-in',
        ['--lib'],
        'the_adapter_answers_as_protobuf_does',
        'src/protojson.rs',
        'let absent = empty.then(',
        'let absent = false.then(',
    ),
    # an Any with an Empty is given a `value`
    Fault(
        'empty-any-out',
        ['--lib'],
        'the_adapter_answers_as_protobuf_does',
        'src/protojson.rs',
        '            ANY | VALUE\n',
        '            ANY | VALUE | EMPTY\n',
    ),
    # a refused input does not say in which member
    Fault(
        'place-in',
        ['--lib'],
        'a_refused_input_says_where',
        'src/protojson.rs',
        '\n        .map_err(|why| why.under(&name.as_str().unwrap_or_default()))',
        '',
    ),
    # a refused input does not say in which item
    Fault(
        'place-of-item',
        ['--lib'],
        'a_refused_input_says_where',
        'src/protojson.rs',
        '                .map_err(|why| why.at(index))\n',
        '',
    ),
    # the library reads an Any whose type comes last, and loses the place
    Fault(
        'type-first',
        ['--lib'],
        'a_refused_input_says_where',
        'src/protojson.rs',
        '            members: (members().filter(is_type))\n                .chain(members().filter(|member| !is_type(member)))\n',
        '            members: members()\n',
    ),
    # a response without a JSON value does not say why
    Fault(
        'reason-out',
        ['--lib'],
        'a_message_without_a_json_value_says_why_and_where',
        'src/protojson.rs',
        '        if noted.why.is_empty() {',
        '        if noted.why.is_empty() || true {',
    ),
    # a response without a JSON value does not say where
    Fault(
        'place-out',
        ['--lib'],
        'a_message_without_a_json_value_says_why_and_where',
        'src/protojson.rs',
        '            self.0.borrow_mut().place.push(step());\n',
        '            drop(step);\n',
    ),
    # what an extension needs is not part of the closure
    Fault(
        'extension-outside',
        ['--lib'],
        'the_kinds_own_value_rows_pass',
        'src/descriptor.rs',
        '.chain(extensions)',
        '.chain(extensions.take(0))',
    ),
    # an extension of an undeclared type is left out in silence
    Fault(
        'extension-dropped',
        ['--lib'],
        'the_kinds_own_value_rows_pass',
        'src/undeclared.rs',
        '                self.lacking.extend(extension.extendee.take());\n',
        '',
    ),
    # the full names of a text are written out before anybody adds them up
    Fault(
        'text-names',
        ['--test', 'schema_limits'],
        'a_text_that_asks_for_much_is_read_or_refused_in_little_memory_and_time',
        'src/text_names.rs',
        '    if !counted.is_ok_and(',
        '    if false && !counted.is_ok_and(',
    ),
    # names are tried without end
    Fault(
        'text-names-tried',
        ['--lib'],
        'a_text_whose_names_can_mean_too_much_is_not_covered',
        'src/text_names.rs',
        '        self.tried.set(tried);\n',
        '',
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
        '                    && (value.kind() != JsonKind::Null || takes_null(&field))\n',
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
        # A case of bridge/tests/cases says how it failed, with the server's record.
        for line in re.findall(r'^ +G-\d+: .*', run.stdout, re.MULTILINE):
            print(line)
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
