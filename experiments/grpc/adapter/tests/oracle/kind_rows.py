#!/usr/bin/env python3
"""kind_rows.py CONFORMANCE: the kind's own rows on schemas, input and output, as values and messages without a network.

Prints `set NAME hex|json CONTENT`, then `ID SET SELECTOR none|json|wire PAYLOAD EXPECTED`, tab separated. protoc
compiles a schema given as text; imports of google/protobuf/ files are left out of the set on purpose. Of data.json only the rows about content that
is a schema are taken: a string protoc refuses is for a compiler to refuse, not for this adapter."""
import json, pathlib, subprocess, sys, tempfile

SCHEMAS = {*range(45, 70), 380, 381, 382, 383, 384, 386, 437, 438, 439, 513, 514}  # of data.json
SKIP = {"G-126": "for implementations without exact numbers", "G-214": "about compression", "G-215": "about compression"}
sets = {}


def compiled(content):
    if not isinstance(content, str):
        return "json", json.dumps(content, separators=(",", ":"))
    with tempfile.TemporaryDirectory() as folder:
        (pathlib.Path(folder) / "schema.proto").write_text(content)
        subprocess.run(["protoc", "-I", folder, "-o", folder + "/set", "schema.proto"], check=True, stderr=subprocess.DEVNULL)
        return "hex", (pathlib.Path(folder) / "set").read_bytes().hex()


rows = []
for name in ("data.json", "input.json", "output.json"):
    for row in json.loads((pathlib.Path(sys.argv[1]) / name).read_text()):
        if row["id"] in SKIP or name == "data.json" and int(row["id"][2:]) not in SCHEMAS:
            continue
        binding = row["obi"]["bindings"][row.get("binding", "call.api")]
        content = json.dumps(row["obi"]["sources"][binding["source"]]["data"]["content"])
        if content not in sets:
            try:
                form = compiled(json.loads(content))
            except subprocess.CalledProcessError:
                continue
            sets[content] = f"s{len(sets)}"
            print("set", sets[content], *form, sep="\t")
        where = row["id"], sets[content], binding["data"]["selector"]
        expected = row["expected"]
        sent = [message["hex"] for message in (expected["rpc"] or {}).get("messages", [])]
        given = expected.get("valuesJson") or []
        inputs = [step["input"] for step in row["steps"] if "input" in step]
        if not inputs and not where[2].endswith("/C"):
            rows.append((*where, "none", "", sent[0] if sent else "refused"))
        for at, value in enumerate(inputs):
            rows.append((*where, "json", value, sent[at] if at < len(sent) else "refused"))
        messages = [step["server"]["message"] for step in row["steps"] if "message" in step.get("server", {})]
        for at, message in enumerate(messages):
            rows.append((*where, "wire", message, given[at] if at < len(given) else "refused"))
for row in rows:
    print(*row, sep="\t")
