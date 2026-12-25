"""Offline SDK mutation controls. Run after building the production observer.

Only patch a temporary source copy. Require a green production run, identical
unselected behavior, specific red witnesses and unchanged passing neighbors.
The extra preference action belongs to this observer, outside the spec manifest.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

import corpus

ROOT = Path(__file__).resolve().parents[3]
VALIDATE = "validate-document"
PREFERENCE = "compare-binding-preference"
MODEL = "crates/openbindings/src/document/model.rs"
CHECKS = "crates/openbindings/src/conformance.rs"
WALK = "crates/openbindings/src/conformance/effective.rs"
FINDINGS = "crates/openbindings/src/conformance/effective/findings.rs"
OBSERVER = "tools/conformance-observer/src/main.rs"
EVALUATOR = "crates/openbindings-json-schema-evaluator/src/lib.rs"
SWITCH = "OB_TEST_MUTATION"


PROFILE = Path(__file__).with_name("preference-cases.json")


def supplement():
    # A separate profile. Preserve exact input numbers, including -0 and exponents.
    profile = json.loads(PROFILE.read_bytes())
    if profile["format"] != "local.preference-cases@1":
        raise ValueError("unexpected declaration profile")
    rows = profile["scenarios"]
    if [c["id"] for c in rows] != [f"PREF-{i:02}" for i in range(1, 13)]:
        raise ValueError("incomplete preference cases")
    cases = []
    for row in rows:
        given, expected = row["given"], row["expected"]
        if row["action"] != PREFERENCE or given["left"] == given["right"]:
            raise ValueError(row["id"])
        signals = {key: [expected[side].get(key) for side in ("left", "right")]
                   for key in ("preference", "deprecated")}
        signals["order"] = expected["order"]
        cases.append(dict(id=row["id"], action=PREFERENCE,
                          given={"document": corpus.read_text(given["documentText"])},
                          pair=dict(left=given["left"], right=given["right"]), expected=signals))
    return cases


def inject(root):
    def edit(path, before, after):
        file = root / path
        source = file.read_text()
        if source.count(before) != 1:
            raise ValueError(f"mutation site changed in {path}: {before}")
        file.write_text(source.replace(before, after))

    def active(name):
        return f'std::env::var("{SWITCH}").as_deref() == Ok("{name}")'

    def skip(name, text, path=CHECKS):
        edit(path, text, f'if !({active(name)}) {{ {text} }}')

    def replace(name, text, wrong, path=CHECKS):
        edit(path, text, f'if {active(name)} {{ {wrong} }} else {{ {text} }}')

    replace("OBI-01", "duplicates.len() != 0", "false")
    skip("OBI-02", "checks.fixed_checked(at.value, Rule::Obi02, result);", FINDINGS)
    skip("OBI-02", 'self.update("OBI-02", RuleStatus::Violated);', FINDINGS)
    replace("OBI-03", "check_version(s) != VersionDecision::Malformed", "true")
    skip("OBI-04", "checks.entry_names(consumer, is_valid_name, NAME_MESSAGE);", WALK)
    # Selected entries and aliases use the consumer's identity and relationship rules.
    marker = "let (code, message) = match rule {"
    edit(FINDINGS, marker, f'if std::env::var("{SWITCH}").as_deref() == Ok(rule) {{ return; }}\n        ' + marker)
    replace("legacy-names", "!name.is_empty()", """!name.is_empty()
        && name.bytes().enumerate().all(|(i, c)| {
            c.is_ascii_alphanumeric() || c == b'_' || (i > 0 && (c == b'-' || c == b'.'))
        })""")
    replace("legacy-aliases", "first != owner", "true", WALK)
    replace("legacy-aliases", "name != entry.key", "true", WALK)
    marker = 'if let Some(dialect) = schema.get("$schema")'
    edit(CHECKS, marker, marker + ' && !(' + active("OBI-09") + ')')
    marker = 'self.fixed_checked(value, rule, checked);\n    }\n    fn fixed_checked('
    edit(CHECKS, marker, 'if !(' + active("OBI-10") + ') { self.fixed_checked(value, rule, checked); }\n    }\n    fn fixed_checked(')
    replace("OBI-11", "!uri::absolute(text) && !text.is_empty() && !text.starts_with('#')", "false")
    for name, marker in (
        ("OBI-12", "for reference in schemas.missing_contained_targets() {"),
        ("OBI-13", "for declarations in schemas.repeated_identifiers() {"),
    ):
        edit(CHECKS, marker, marker + f' if {active(name)} {{ continue; }}')
    marker = 'if node.resource == 0\n                && let Some(anchor)'
    edit(CHECKS, marker, f'if !({active("OBI-14")}) && node.resource == 0 && let Some(anchor)')
    marker = 'VersionRefusal::new(&declared)'
    edit(CHECKS, marker, f'if {active("all-lines")} {{ return None; }}\n    ' + marker)
    marker = "checks.version(consumer);"
    edit(WALK, marker, marker + """
    let value = consumer;
    let c = &mut checks;
    match std::env::var("OB_TEST_MUTATION").as_deref() {
        Ok("reject-claims") => {
            for entry in value.get("bindings").and_then(|m| m.members()).into_iter().flatten() {
                if entry.value.get("idempotent").is_some() {
                    c.update_evidence(Rule::Obi02, RuleStatus::Violated);
                }
            }
        }
        Ok("source-schema") => {
            for entry in value.get("sources").and_then(|m| m.members()).into_iter().flatten() {
                if let Some(data) = entry.value.get("data") {
                    c.fixed_checked(data, Rule::Obi10, fixed_schema::check_with_retained(data, true, 4096, |_, _| false));
                }
            }
        }
        Ok("closed-root") => {
            if value.view().members().into_iter().flatten().any(|m|
                m.name.as_str().is_some_and(|s| s.starts_with("x-"))) {
                c.update_evidence(Rule::Obi02, RuleStatus::Violated);
            }
        }
        _ => {}
    }""")
    for name, marker, wrong in (
        ("keys-only", "let key = self.operations_index().names.get(name)?;", "self.operation(name)"),
        ("no-examples", "self.examples_index().map(|entries| {", "None"),
        ("no-preference", 'self.value().get("preference").map(|value| {', "None"),
    ):
        edit(MODEL, marker, f'if {active(name)} {{ return {wrong}; }}\n        ' + marker)
    marker = 'pub fn preference(&self) -> Option<i64> {'
    edit(MODEL, marker, marker + f"""
        if {active("default-zero")} && self.value().get("preference").is_none() {{ return Some(0); }}
        if {active("suppress-deprecated")} && self.deprecated() == Some(true) {{ return None; }}
""")
    # Kinds compare as exact JSON strings; fold their decoded text instead.
    replace("fold-kind", 'name.as_string().expect("conformant kind").eq_str(kind)',
            'name.as_str().expect("conformant kind").eq_ignore_ascii_case(kind)', MODEL)
    marker = "if detail == Detail::Explain {"
    edit(EVALUATOR, marker, f'if {active("always-satisfies")} {{ return ValueOutcome::Satisfies; }}\n        ' + marker)
    marker = "patterns::ResultKind::Invalid(message) => {"
    edit("crates/openbindings-json-schema-evaluator/src/semantic/mod.rs", marker,
         marker + f' if {active("invalid-nonmatch")} {{ return Ok(FALSE); }}')
    marker = 'pub fn source(&self) -> Source {'
    for position in ("first", "last"):
        edit(MODEL, marker, marker + f"""
        if {active("source-" + position)} {{
            let member = self.document().value().get("sources").unwrap().members().unwrap().{"next" if position == "first" else "last"}().unwrap();
            return self.document().source(&member.name.as_str().unwrap()).unwrap();
        }}
""")
    semantic = "crates/openbindings-json-schema-evaluator/src/semantic/mod.rs"
    for tail in ("absent(name)", "!out.contains_key(name)"):
        marker = "anchors.iter().any(|(_, dynamic)| *dynamic) && " + tail
        edit(semantic, marker,
             f'!({active("static-only")}) && anchors.iter().any(|(_, dynamic)| *dynamic) && '
             f'({active("nearest-dynamic")} || {tail})')
    replace("static-anchor", "dynamic.then_some(decoded)", "Some(decoded)",
            "crates/openbindings-internal-schema/src/space/original.rs")
    # The following switches model wrong readings at the observer boundary.
    # Treat an ordinary reference as dynamic in documents declaring dynamic anchors.
    marker = 'let mut out = json!({"id":request["id"],"executed":true});'
    edit(OBSERVER, marker, marker + f"""
            let data = if {active("ordinary-dynamic")} && request["action"] == "validate-operation-values" {{
                let text = std::str::from_utf8(&data).unwrap();
                if text.contains(r#""$dynamicAnchor""#) {{
                    text.replace(r#""$ref":"#, r#""$dynamicRef":"#).into_bytes()
                }} else {{ data }}
            }} else {{ data }};
""")
    edit(OBSERVER, "match (a, b) {", f'let pair = if {active("reverse")} {{ (b,a) }} else {{ (a,b) }}; match pair {{')
    replace("break-tie", '"equal"', '"left"', OBSERVER)


def run(binary, cases, mutation="", *, evidence=None):
    queries = []
    for case in cases:
        query = corpus.request(case)
        query["given"].update(case.get("pair", {}))
        queries.append(json.dumps(query))
    result = subprocess.run([binary], input="\n".join(queries) + "\n", text=True,
                            env={**os.environ, SWITCH: mutation}, capture_output=True,
                            check=True, timeout=120)
    if result.stderr:
        raise RuntimeError(result.stderr)
    rows = [json.loads(line) for line in result.stdout.splitlines()]
    errors = corpus.reconcile(cases, rows)
    if errors:
        if evidence is not None:
            observed = {r["id"] for r in rows}
            missing = [c["id"] for c in cases if c["id"] not in observed]
            evidence.update(received=len(rows), missingCount=len(missing), missing=missing[:8])
        raise ValueError(errors)
    return {r["id"]: r for r in rows}


def passes(case, row):
    if case["action"] == PREFERENCE:
        return json.dumps(row["signals"], sort_keys=True) == json.dumps(case["expected"], sort_keys=True)
    return corpus.judge(case, row)


def build(root):
    for directory in ("crates", "tools/conformance-observer"):
        shutil.copytree(ROOT / directory, root / directory, ignore=shutil.ignore_patterns("target", ".git", "node_modules"))
    shutil.copy2(ROOT / "Cargo.toml", root)
    shutil.copy2(ROOT / "rust-toolchain.toml", root)
    inject(root)
    env = dict(os.environ, CARGO_TARGET_DIR=str(root / "target"), CARGO_PROFILE_DEV_DEBUG="0", CARGO_INCREMENTAL="0")
    subprocess.run(["cargo", "build", "--locked", "--offline", "--manifest-path",
                    "tools/conformance-observer/Cargo.toml"], cwd=root, env=env, check=True, timeout=420)
    return root / "target/debug/sdk-production-observer"


# Fixture offsets are zero-based. Pin one specific failure and the full failure
# count for each independent switch on this SDK's frozen corpus revision.
RULES = [(2, 7), (1, 69), (3, 10), (15, 2), (1, 2), (1, 7), (1, 6),
         (3, 5), (7, 7), (9, 17), (3, 3), (9, 12), (11, 5), (0, 11)]
FAULTS = {f"OBI-{i:02}": (f"document/OBI-{i:02}.json#/tests/{at}", count)
          for i, (at, count) in enumerate(RULES, 1)}
FAULTS.update({
    "all-lines": ("CONFORMANCE-07", 1),
    "legacy-names": ("document/OBI-04.json#/tests/8", 14),
    "legacy-aliases": ("document/OBI-05.json#/tests/3", 2),
    "reject-claims": ("document/section-5.json#/tests/0", 4),
    "source-schema": ("document/section-5.2.json#/tests/0", 9),
    "closed-root": ("document/section-12.json#/tests/0", 5),
    "keys-only": ("NAMES-01", 3),
    "no-examples": ("EXAMPLES-01", 7),
    "fold-kind": ("KINDS-02", 3),
    "always-satisfies": ("VALUES-01", 72),
    "invalid-nonmatch": ("VALUES-59", 10),
    "source-first": ("KINDS-20", 1),
    "source-last": ("KINDS-18", 1),
    "static-only": ("DYNAMIC-01", 2),
    "nearest-dynamic": ("DYNAMIC-04", 2),
    "static-anchor": ("DYNAMIC-03", 1),
    "ordinary-dynamic": ("DYNAMIC-02", 1),
    "no-preference": ("PREF-01", 11),
    "default-zero": ("PREF-03", 4),
    "suppress-deprecated": ("PREF-06", 5),
    "reverse": ("PREF-01", 5),
    "break-tie": ("PREF-07", 2),
})


def inspect(name, sample, clean, actual, *, evidence=None):
    witness, count = FAULTS[name]
    misses = [c["id"] for c in sample if not passes(c, actual[c["id"]])]
    if evidence is not None:
        evidence.update(actualCount=len(misses), missedSample=misses[:8])
    if witness not in misses or len(misses) != count:
        raise ValueError((name, "missing witness or unexpected failure count", misses))
    wrong = actual[witness]
    if name.startswith("OBI-"):
        wanted = "non-conformant" if name in ("OBI-03", "OBI-04") else "conformant"
        if wrong["rules"][name] != "satisfied" or wrong["outcome"] != wanted:
            raise ValueError((name, "unexpected rule failure", wrong))
    elif name in ("all-lines", "legacy-names", "legacy-aliases", "reject-claims", "source-schema", "closed-root", "keys-only", "fold-kind"):
        expected = {"all-lines": "conformant", "keys-only": "not-found", "fold-kind": "meets"}
        if wrong["outcome"] != expected.get(name, "non-conformant"):
            raise ValueError((name, "wrong outcome", wrong))
    elif name in ("source-first", "source-last"):
        if wrong["outcome"] != ("meets" if name == "source-last" else "does-not-meet"):
            raise ValueError((name, "unexpected source result", wrong))
    elif name in ("static-only", "nearest-dynamic", "static-anchor", "ordinary-dynamic"):
        expected = {
            "static-only": ["satisfies"] * 3 + ["fails"] * 2,
            "nearest-dynamic": ["satisfies"] * 4,
            "static-anchor": ["fails"] * 2,
            "ordinary-dynamic": ["satisfies", "fails", "satisfies", "fails", "fails"],
        }
        if [value["status"] for value in wrong["values"]] != expected[name]:
            raise ValueError((name, "unexpected dynamic-scope result", wrong))
    elif name == "no-examples" and wrong["examples"] != []:
        raise ValueError((name, "expected omitted examples", wrong))
    elif name in ("always-satisfies", "invalid-nonmatch"):
        status = "satisfies" if name == "always-satisfies" else "fails"
        if wrong["values"][0]["status"] != status:
            raise ValueError((name, "unexpected value verdict", wrong))
    if witness.startswith("PREF-"):
        expected = {
            "no-preference": ([None, None], "unstated"),
            "default-zero": ([0, -5], "left"),
            "suppress-deprecated": ([None, -9007199254740991], "unstated"),
            "reverse": ([10, 0], "right"),
            "break-tie": ([1, 1], "left"),
        }
        signals = wrong["signals"]
        if (signals["preference"], signals["order"]) != expected[name]:
            raise ValueError((name, "unexpected preference error", wrong))
        if any(not i.startswith("PREF-") or "signals" not in actual[i] for i in misses):
            raise ValueError((name, "unexpected collateral failure"))
        if any(actual[c["id"]] != clean[c["id"]] for c in sample if c["action"] != PREFERENCE):
            raise ValueError((name, "official observation changed"))
    changed = [i for i in misses if clean[i].get("outcome") != actual[i].get("outcome")]
    unchanged = sum(actual[i] == clean[i] for i in actual)
    if not unchanged:
        raise ValueError((name, "no unchanged neighbors"))
    allowed = {}
    for i, row in actual.items():
        if i not in misses and row != clean[i]:
            allowed[i] = sorted(k for k in row.keys() | clean[i].keys() if row.get(k) != clean[i].get(k))
    return dict(tested=len(sample), identical=unchanged, missed=misses, outcomeChanges=changed,
                changedButAccepted=allowed,
                witness=witness, production=clean[witness], faulty=wrong)


MAX_RECEIPT = 256 * 1024


def snapshot(row):
    data = json.dumps(row)
    if len(data) <= 8192:
        return row
    return {"truncated": True, "preview": data[:2048], "sha256": hashlib.sha256(data.encode()).hexdigest()}


def write_receipt(path, report):
    data = (json.dumps(report, indent=2) + "\n").encode()
    if len(data) > MAX_RECEIPT:
        raise ValueError("receipt size limit exceeded")
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as tmp:
        tmp.write(data)
    os.replace(tmp.name, path)


def verify(path, run_id):
    if path.stat().st_size > MAX_RECEIPT:
        raise ValueError("oversize fault receipt")
    report = json.loads(path.read_bytes())
    verify_report(report, run_id)


def verify_report(report, run_id):
    if report["runId"] != run_id:
        raise ValueError("stale fault receipt")
    if report["status"] != "passed" or set(report["faults"]) != set(FAULTS):
        raise ValueError("incomplete fault receipt")
    if report.get("preferenceSha256") != hashlib.sha256(PROFILE.read_bytes()).hexdigest():
        raise ValueError("wrong preference inputs")
    if report["manifestSha256"] != hashlib.sha256((corpus.CORPUS / "manifest.json").read_bytes()).hexdigest():
        raise ValueError("wrong corpus")
    if (report["official"], report["supplemental"], report["validation"], report["inactiveIdentical"]) != (513, 12, 386, 525):
        raise ValueError("incomplete baseline")
    for name, (witness, count) in FAULTS.items():
        entry = report["faults"][name]
        total = 386 if witness.startswith(("document/", "CONFORMANCE-")) else 525
        if (entry["production"] == entry["faulty"]
                or set(entry["missed"]).intersection(entry["changedButAccepted"])
                or entry["identical"] < 1
                or entry["witness"] != witness or witness not in entry["missed"]
                or len(set(entry["missed"])) != count or len(entry["missed"]) != count
                or entry["tested"] != total
                or entry["identical"] + count + len(entry["changedButAccepted"]) != total
                or entry["production"]["id"] != witness or entry["faulty"]["id"] != witness):
            raise ValueError(("incomplete fault evidence", name))


def exercise(args, report):
    def checkpoint(stage, **context):
        report.update(stage=stage, active=context)
        write_receipt(args.receipt, report)
        return context

    checkpoint("load")
    cases = corpus.load()
    extra = supplement()
    all_cases = cases + extra
    validations = [c for c in cases if c["action"] == VALIDATE]
    report.update(preferenceSha256=hashlib.sha256(PROFILE.read_bytes()).hexdigest(),
                  official=len(cases), supplemental=len(extra), validation=len(validations),
                  manifestSha256=hashlib.sha256((corpus.CORPUS / "manifest.json").read_bytes()).hexdigest())
    active = checkpoint("production", expectedRows=len(all_cases))
    clean = run(args.binary, all_cases, evidence=active)
    failures = [c for c in all_cases if not passes(c, clean[c["id"]])]
    if failures:
        case = failures[0]
        active.update(count=len(failures), witness=case["id"], expected=snapshot(case["expected"]),
                      production=snapshot(clean[case["id"]]))
        raise ValueError("production failures")
    report["preferences"] = {c["id"]: clean[c["id"]]["signals"] for c in extra}
    print(f"Production passed {len(cases)} pinned and {len(extra)} supplemental cases")
    with tempfile.TemporaryDirectory() as directory:
        checkpoint("build")
        binary = build(Path(directory))
        active = checkpoint("inactive", expectedRows=len(all_cases))
        inactive = run(binary, all_cases, evidence=active)
        if inactive != clean:
            key = next(i for i in clean if clean[i] != inactive[i])
            active.update(witness=key, production=snapshot(clean[key]), inactive=snapshot(inactive[key]))
            raise ValueError("inactive switches changed results")
        report["inactiveIdentical"] = len(clean)
        for name, (witness, count) in FAULTS.items():
            # A wrong validator can invalidate proof-dependent operations.
            sample = validations if witness.startswith(("document/", "CONFORMANCE-")) else all_cases
            active = checkpoint("fault", name=name, witness=witness, expectedCount=count,
                                expectedRows=len(sample), production=snapshot(clean[witness]))
            actual = run(binary, sample, name, evidence=active)
            active["faulty"] = snapshot(actual[witness])
            result = inspect(name, sample, clean, actual, evidence=active)
            report["faults"][name] = result
            print(f"{name}: {len(result['missed'])}/{len(sample)} rejected including {witness}")


def main():
    parser = argparse.ArgumentParser()
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--binary", type=Path)
    mode.add_argument("--verify", action="store_true")
    parser.add_argument("--receipt", type=Path, required=True)
    parser.add_argument("--run-id", default="local")
    args = parser.parse_args()
    if args.verify:
        verify(args.receipt, args.run_id)
        return
    args.receipt.parent.mkdir(exist_ok=True, parents=True)
    report = dict(runId=args.run_id, status="incomplete", stage="start", faults={})
    try:
        if args.receipt.exists() or args.receipt.is_symlink():
            raise ValueError("stale receipt at output path, use a fresh path")
        exercise(args, report)
        report.update(status="passed", stage="complete")
        report.pop("active")
        verify_report(report, args.run_id)
        write_receipt(args.receipt, report)
    except Exception as error:
        report.update(status="failed", error=dict(type=type(error).__name__, message=str(error)[:512]))
        try:
            write_receipt(args.receipt, report)
        except ValueError:
            # Keep the diagnostic and completed fault names if a malformed
            # result makes the accumulated evidence too large.
            write_receipt(args.receipt, dict(runId=args.run_id[:128], status="failed", stage=report["stage"],
                                             completed=list(report["faults"]), error=report["error"],
                                             active=snapshot(report.get("active")), truncated=True))
        raise


if __name__ == "__main__":
    main()
