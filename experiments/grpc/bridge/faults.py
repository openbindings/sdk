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
CONSENT = """                && supplied.reflection.is_none()
                && !self.host.reflects_unasked(),
"""
SERVED = "a_refusal_no_connection_and_no_answer_are_told_apart"

faults.ADAPTER = HERE
faults.FAULTS = [
    faults.Fault(name, target, test, file, text, faulty)
    for name, target, test, file, text, faulty in [
        # a server is asked for its schema although nobody agreed
        (
            "without-consent",
            REFLECTION,
            "a_missing_schema_is_a_need_the_call_reports_before_it_dials",
            "src/lib.rs",
            CONSENT,
            "                && false,\n",
        ),
        # the host's rule is not read
        (
            "rule-ignored",
            REFLECTION,
            "a_host_can_allow_the_calls_own_server_to_be_asked",
            "src/lib.rs",
            CONSENT,
            "                && supplied.reflection.is_none(),\n",
        ),
        (
            "metadata-lost",
            REFLECTION,
            "metadata_goes_out_as_supplied_or_not_at_all",
            "src/context.rs",
            "for (key, value) in &supplied.metadata {",
            "for (key, value) in supplied.metadata.iter().skip(1) {",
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
    ]
]

if __name__ == "__main__":
    sys.exit(faults.main())
