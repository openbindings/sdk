#!/usr/bin/env python3
"""Deliberate faults in the bridge and its puller, run as ../adapter/faults.py runs the
adapter's. Run the ordinary tests first.

    python3 faults.py [NAME ...]        all of them, or only those named
"""
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "adapter"))
import faults  # noqa: E402

REFLECTION = ["--test", "reflection"]
ELSEWHERE = "another_server_is_asked_about_and_gets_no_credential_of_the_first"
SERVED = "a_refusal_no_connection_and_no_answer_are_told_apart"

faults.ADAPTER = HERE
faults.FAULTS = [
    faults.Fault(name, target, test, file, text, faulty)
    for name, target, test, file, text, faulty in [
        # the host is never told of an attempt
        (
            "host-not-told",
            ["--test", "single_input"],
            "a_host_learns_whether_the_call_may_have_been_sent",
            "src/lib.rs",
            "self.host.watches(&interaction);",
            "",
        ),
        # a server is asked for its schema although the host said no
        (
            "without-consent",
            REFLECTION,
            "a_server_is_not_asked_for_its_schema_unless_the_host_agrees",
            "src/lib.rs",
            "if !agreed {",
            "if false {",
        ),
        # the rule for the call's own server is not read
        (
            "rule-ignored",
            REFLECTION,
            "a_host_can_allow_the_calls_own_server_to_be_asked",
            "src/context.rs",
            "self.reflection == Reflection::SameServer && !target.elsewhere",
            "false && !target.elsewhere",
        ),
        # the rule covers a server that context puts in place of the source's
        (
            "elsewhere-unasked",
            REFLECTION,
            ELSEWHERE,
            "src/context.rs",
            "self.reflection == Reflection::SameServer && !target.elsewhere",
            "self.reflection == Reflection::SameServer",
        ),
        # a host's list of addresses does not say which destinations are allowed
        (
            "unlisted-destination",
            REFLECTION,
            "a_host_can_say_where_destinations_are_reached",
            "src/context.rs",
            "if address_of(destination).is_some() =>",
            "if address_of(destination).is_some() || true =>",
        ),
        (
            "credential-elsewhere",
            REFLECTION,
            ELSEWHERE,
            "src/context.rs",
            "!target.unsettled && key.eq_ignore_ascii_case(&target.server)",
            "!target.unsettled && key.starts_with(\"grpc\")",
        ),
        # a client certificate held for one server is presented to another
        (
            "certificate-elsewhere",
            REFLECTION,
            "tls_material_of_the_host_is_used_for_reflection_and_the_call",
            "src/context.rs",
            "held.server == *target.address.destination()",
            "held.server.port() != 0",
        ),
        (
            "metadata-lost",
            REFLECTION,
            "metadata_goes_out_as_supplied_or_not_at_all",
            "src/context.rs",
            "in supplied.placed(&target)? {",
            "in supplied.placed(&target)?.into_iter().skip(1) {",
        ),
        (
            "question-first",
            REFLECTION,
            "an_input_that_cannot_be_sent_outranks_the_question",
            "src/lib.rs",
            "if let Some(checks) = checks {",
            "if let Some(checks) = checks.filter(|_| false) {",
        ),
        # the server's status is reported as an outcome nobody knows
        (
            "status-unknown",
            REFLECTION,
            SERVED,
            "src/lib.rs",
            "=> coded(STATUS),",
            "=> InvocationError::execution_failed(),",
        ),
        # a call that was never opened is reported as one that may have run
        (
            "not-opened-unknown",
            REFLECTION,
            SERVED,
            "src/lib.rs",
            "| AdapterOutcome::Failed(Failure::Refused(_)) => InvocationError::refused(),",
            "=> InvocationError::refused(),",
        ),
        # the call gets the full time again after reflection
        (
            "time-renewed",
            REFLECTION,
            "the_callers_time_covers_reflection_input_and_the_call",
            "src/lib.rs",
            "Some(until) => resolved.authorize_until(&grant, until),",
            "Some(_) => resolved.authorize(&grant),",
        ),
        (
            "gap-hidden",
            REFLECTION,
            "only_what_the_server_lists_is_offered_and_a_gap_is_named",
            "src/pull.rs",
            "if self.undescribed().iter().any(|name| name == service) {",
            "if false {",
        ),
        (
            "edits-hidden",
            ["--test", "pull"],
            "what_the_author_wrote_is_kept_and_only_reported",
            "src/pull.rs",
            "if judged == Judged::Different {",
            "if false {",
        ),
        # an enum is taken for what the lowered file's syntax says
        (
            "edition-ignored",
            ["--test", "pull"],
            "every_edition_is_offered_with_what_its_features_say",
            "src/schema.rs",
            "if Catalog::is_closed(enumeration) {",
            'if enumeration.parent_file().file_descriptor_proto().syntax() != "proto3" {',
        ),
        # each row names every field its method reaches
        (
            "all-named",
            ["--test", "pull"],
            "many_methods_that_share_many_types_are_pulled_in_a_small_answer",
            "src/schema.rs",
            'if self.names.len() == NAMED {',
            'if self.names.len() == usize::MAX {',
        ),
        # what a method loses far away has no name
        (
            "far-loss-hidden",
            ["--test", "pull"],
            "a_loss_far_from_the_method_is_still_reported",
            "src/schema.rs",
            '                if !near.contains(&goal) {',
            '                if false {',
        ),
        # nobody adds up the rows
        (
            "row-size",
            ["--test", "pull"],
            "an_answer_that_would_be_too_large_is_refused_with_a_way_out",
            "src/pull.rs",
            '        self.size += row.to_string().len();\n',
            '',
        ),
        # a method is added although it leads to a schema that differs
        (
            "differing-ignored",
            ["--test", "pull"],
            "only_methods_that_lead_to_a_differing_schema_are_left_out",
            "src/schema.rs",
            '                    pending.extend(&users[place]);\n',
            '',
        ),
    ]
]

# A call given up reaches the server as a reset with CANCEL, never as a finished input and
# never as an error of this side's. Each of these tests has to see both.
GIVEN_UP = {
    "sdk_bridge": (
        "cancel_and_output_drop_reset_rather_than_half_close",
        "dropping_unclosed_input_resets_the_call_directly_and_through_the_sdk",
    ),
    "server_first": (
        "sdk_bad_value_after_demand_cancels_once_without_replay",
        "sdk_half_close_cancel_and_drops_after_demand",
    ),
    "gate_start": (
        "cancellation_before_first_demand_dials_nothing_and_after_greeting_resets",
    ),
}
faults.FAULTS += [
    faults.Fault(f"{name}-{number}", ["--test", target], test, file, text, faulty, also)
    for name, file, text, faulty, also in [
        (
            "given-up-is-finished",
            "../adapter/src/call.rs",
            *faults.LOOKS_COMPLETE[1:],
        ),
        (
            "given-up-is-an-error",
            "../adapter/src/connect.rs",
            "h2::Reason::CANCEL",
            "h2::Reason::INTERNAL_ERROR",
            (),
        ),
    ]
    for number, (target, test) in enumerate(
        ((target, test) for target, tests in GIVEN_UP.items() for test in tests), 1
    )
]

if __name__ == "__main__":
    sys.exit(faults.main())
