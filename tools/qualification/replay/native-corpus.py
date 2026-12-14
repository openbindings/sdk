"""Native draft qualification. Use the existing exact carriage and strict value judge."""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import subprocess
import sys

import corpus


def load(root):
    directory = root / "conformance"
    manifest = corpus.read(directory / "manifest.json")
    paths = ["manifest.json", "fixture.schema.json", "scenario.schema.json"]
    cases = []
    for file in manifest["files"]:
        path = file["path"]
        paths.append(path)
        tests = corpus.read(directory / path)["tests"]
        if len(tests) != int(file["tests"]):
            raise ValueError(path)
        for i, test in enumerate(tests):
            if "assessment" in test:
                outcome = {"valid": "conformant", "invalid": "non-conformant",
                           "undetermined": "undetermined"}[test["assessment"]]
            else:
                outcome = "conformant" if test["valid"] else "non-conformant"
            expected = {"outcome": outcome, "violates": test.get("violates", []),
                        "notViolated": test.get("notViolated", [])}
            cases.append(dict(id=f"{path}#/tests/{i}", action="validate-document",
                              given=test, expected=expected))
    for file in manifest["scenarioFiles"]:
        path = file["path"]
        paths.append(path)
        data = corpus.read(directory / path)
        if (data["format"] != "openbindings.document-scenarios@4"
                or len(data["scenarios"]) != int(file["scenarios"])):
            raise ValueError(path)
        cases.extend(data["scenarios"])
    digest = hashlib.sha256()
    for path in sorted(paths):
        digest.update(path.encode() + b"\0" + (directory / path).read_bytes() + b"\0")
    return cases, digest.hexdigest()


def request(case):
    result = corpus.request(case)
    resources = []
    for resource in case["given"].get("nativeResources", []):
        item = {"uri": resource["uri"]}
        if resource.get("unavailable"):
            item["unavailable"] = True
        elif resource.get("absent"):
            item["absent"] = True
        else:
            item["documentBase64"] = base64.b64encode(corpus.carriage(resource)).decode()
        resources.append(item)
    result["given"]["nativeResources"] = resources
    return result


def passes(case, actual):
    if case["action"] == "validate-document":
        if actual.get("outcome") == "not-assessed":
            return corpus.judge(case, actual)
        if set(actual.get("rules", {})) != {f"OBI-{i:02}" for i in range(1, 17)}:
            return False
    if "assessment" in case["given"]:
        # Additional native checks for this corpus. Its explicit unavailable
        # registrations are reached. Combined impossibilities carry no
        # minimum rule and must not be presented as individual violations.
        gap = any(r.get("unavailable") for r in case["given"]["nativeResources"])
        if actual.get("complete") != (not gap) or "contradiction" not in actual:
            return False
        outcome = case["expected"]["outcome"]
        if outcome == "undetermined":
            return (actual.get("outcome") == outcome and not actual["contradiction"]
                    and "violated" not in actual["rules"].values())
        if outcome == "non-conformant" and not case["expected"]["violates"]:
            if not actual["contradiction"] or "violated" in actual["rules"].values():
                return False
    return corpus.judge(case, actual)


def negative_controls(case, row):
    """Wrong answers that the document judge must reject, independent of SDK behavior."""
    for outcome in ("conformant", "non-conformant", "undetermined", "not-assessed"):
        if outcome != row["outcome"]:
            yield dict(row, outcome=outcome)
    for key, wrong in (("violates", "met"), ("notViolated", "violated")):
        for rule in case["expected"].get(key, []):
            yield dict(row, rules={**row["rules"], rule: wrong})
    if "assessment" in case["given"]:
        yield dict(row, complete=not row["complete"])
        if row["contradiction"]:
            yield dict(row, rules={**row["rules"], "OBI-02": "violated"})


def run(cases, binary, output):
    stream = "".join(json.dumps(request(c)) + "\n" for c in cases)
    result = subprocess.run([binary], input=stream, encoding="utf-8", stdout=subprocess.PIPE,
                            timeout=180, check=True)
    output.write_text(result.stdout)
    observed = [json.loads(line) for line in result.stdout.splitlines()]
    errors = corpus.reconcile(cases, observed)
    if errors:
        raise ValueError(errors)
    return {row["id"]: row for row in observed}


def check_baseline(baseline, by_id):
    # Naming revisions change these expectations only. All inputs, including
    # exact document bytes and evidence, still have to match the pinned suite.
    revised = {}
    for rule, indices in {"02": [82], "04": [8, 9, 10, 11, 13, 22, 24, 25, 26, 27, 28, 31, 32],
                          "05": [3, 4]}.items():
        for index in indices:
            revised[f"document/OBI-{rule}.json#/tests/{index}"] = {
                "outcome": "conformant", "violates": [], "notViolated": []}
    for rule, index, residual in [("02", 59, "06"), ("02", 62, "08"),
                                  ("02", 72, "07"), ("04", 20, "06")]:
        revised[f"document/OBI-{rule}.json#/tests/{index}"] = {
            "outcome": "non-conformant", "violates": ["OBI-" + residual], "notViolated": []}
    for original in baseline:
        current = by_id[original["id"]]
        if request(original) != request(current) or revised.get(original["id"], original["expected"]) != current["expected"]:
            raise ValueError(f'Changed baseline case {original["id"]}')
    return len(revised)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("spec", type=Path)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    schema = Path(__file__).resolve().parents[3] / "crates/openbindings-internal-schema/src/fixed_schema/native-draft.json"
    if schema.read_bytes() != (args.spec / "openbindings.schema.json").read_bytes():
        raise ValueError("Local qualification schema differs from the draft")
    cases, digest = load(args.spec)
    by_id = {c["id"]: c for c in cases}
    if len(by_id) != len(cases):
        raise ValueError("Duplicate manifest case")
    baseline = corpus.load()
    revised = check_baseline(baseline, by_id)
    observed = run(cases, args.binary, args.output)
    print("corpusDigest", digest)
    print("Baseline inputs unchanged", len(baseline), "revised naming expectations", revised)
    failed = []
    controls = 0
    for case in cases:
        actual = observed[case["id"]]
        if not passes(case, actual):
            failed.append(case["id"])
            print(case["id"], case["expected"], str(actual)[:800])
        elif case["action"] == "validate-document":
            for wrong in negative_controls(case, actual):
                if passes(case, wrong):
                    raise ValueError(f'Judge accepted altered evidence for {case["id"]}')
                controls += 1
    print("Rejected synthetic wrong answers", controls)
    print("Passed", len(cases) - len(failed), "of", len(cases))
    return bool(failed)


if __name__ == "__main__":
    sys.exit(main())
