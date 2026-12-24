#!/usr/bin/env python3
"""rows.py CONFORMANCE > rows.json: the kind's own rows on `input` and `output`, for main.rs.

Only the schemas change: protoc compiles those given as text, since the adapter does not read
them, and each stands once, by name, as the octets of its descriptor set in hexadecimal."""
import json
import pathlib
import subprocess
import sys
import tempfile

sets, rows = {}, []


def compiled(content):
    if not isinstance(content, str):
        return content
    with tempfile.TemporaryDirectory() as folder:
        folder = pathlib.Path(folder)
        (folder / "schema.proto").write_text(content)
        command = ["protoc", "-I", folder, "-o", folder / "set", "schema.proto"]
        subprocess.run(command, check=True, stderr=subprocess.DEVNULL)
        return (folder / "set").read_bytes().hex()


for row in json.loads((pathlib.Path(sys.argv[1]) / "adaptation.json").read_text()):
    assert list(row["obi"]["sources"]) == ["api"] and list(row["obi"]["bindings"]) == ["call.api"]
    source = row["obi"]["sources"]["api"]["data"]
    content = json.dumps(source["content"])
    if content not in sets:
        sets[content] = f"s{len(sets)}", compiled(source["content"])
    rows.append(
        {
            "id": row["id"],
            "set": sets[content][0],
            "location": source["location"],
            "data": row["obi"]["bindings"]["call.api"]["data"],
            "context": row.get("context", {}),
            "steps": row["steps"],
            "expected": row["expected"],
        }
    )
print("{")
print('"sets": ' + json.dumps(dict(sets.values())) + ",")
print('"rows": [\n' + ",\n".join(map(json.dumps, rows)) + "\n]")
print("}")
