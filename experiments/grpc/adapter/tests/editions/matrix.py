#!/usr/bin/env python3
"""Local protobuf coverage matrix. Standard library only; the one program run is protoc.

make    compile synthetic schemas, require that protoc accepts or rejects each as stated,
        and write descriptor bytes plus canonical JSON for tests/editions_matrix.rs.
report  re-read what that test wrote back and compare it with protoc's bytes.

Three questions stay apart: does protoc accept the schema, do the libraries keep what its
descriptor says, and what does the adapter answer. A fact is read from raw descriptor
bytes by the wire reader below, never through prost. A lost fact is a loss, not support.
"""
import argparse
import base64
import collections
import json
import pathlib
import shutil
import struct
import subprocess
import sys

# --------------------------------------------------------------------------- schemas

PROBE = """
service Probe { rpc Call(Ask) returns (Reply); rpc Plain(Reply) returns (Reply); }
message Reply {}
"""


def case(syntax, body, imports=""):
    return f"{syntax}\npackage matrix;\n{imports}\n{body}\n{PROBE}"


P2, P3 = 'syntax = "proto2";', 'syntax = "proto3";'
E23, E24 = 'edition = "2023";', 'edition = "2024";'
DEP = 'import "dep.proto";'
STRING_ASK = "message Ask { string id = 1; }"

OPTS = P3 + """
package opts;
import "google/protobuf/descriptor.proto";
message Detail { string text = 1; int32 level = 2; }
enum Tier { TIER_UNSPECIFIED = 0; TIER_GOLD = 1; }
extend google.protobuf.FileOptions { string on_file = 50001; }
extend google.protobuf.MessageOptions { Detail on_message = 50002; }
extend google.protobuf.FieldOptions { int32 on_field = 50003; }
extend google.protobuf.OneofOptions { bool on_oneof = 50004; }
extend google.protobuf.EnumOptions { Tier on_enum = 50005; }
extend google.protobuf.EnumValueOptions { string on_value = 50006; }
extend google.protobuf.ServiceOptions { string on_service = 50007; }
extend google.protobuf.MethodOptions { string on_method = 50008; }
"""

OPTIONS_CASE = P3 + """
package matrix;
import "opts.proto";
option go_package = "local/matrix";
option (opts.on_file) = "file";
message Ask {
  option (opts.on_message) = { text: "m" level: 2 };
  string id = 1 [deprecated = true, (opts.on_field) = 7];
  oneof pick { option (opts.on_oneof) = true; string a = 2; string b = 3; }
}
enum Kind {
  option (opts.on_enum) = TIER_GOLD;
  KIND_UNSPECIFIED = 0 [(opts.on_value) = "zero"];
}
service Probe {
  option (opts.on_service) = "service";
  rpc Call(Ask) returns (Reply) { option (opts.on_method) = "method"; }
  rpc Plain(Reply) returns (Reply);
}
message Reply {}
"""

IN = "in range"
OUT = "out of range"
SUPPORTED = "supported"
CANDIDATE = "refusal the candidate requires"
LIBRARY = "library limitation, withheld by the adapter"
BOTH = "out of candidate range; refused today only because Editions sets are withheld"
MISLABELLED = "library limitation, reported as invalid content"

Case = collections.namedtuple("Case", "files must candidate verdict")
# `must` lists facts protoc's own bytes have to show, or the case tests nothing.
CASES = {
    "proto2_plain": Case(
        {"case.proto": case(P2, """message Ask {
  optional string id = 1 [default = "x"]; optional Kind kind = 2; repeated int32 n = 3 [packed = true];
}
enum Kind { KIND_A = 1; }""")},
        ["matrix.Ask.n option 2 = 1"], IN, SUPPORTED),
    "proto2_required": Case(
        {"case.proto": case(P2, "message Ask { required string id = 1; }")},
        ["matrix.Ask.id label = 2"], "Call out of range, Plain in range", CANDIDATE),
    "proto2_group": Case(
        {"case.proto": case(P2, "message Ask { optional group Inner = 1 { optional string id = 1; } }")},
        ["matrix.Ask.inner type = 10"], "Call out of range, Plain in range", CANDIDATE),
    "proto2_outside": Case(
        {"case.proto": case(P2, """message Ask { optional string id = 1; }
message Unreached { required string id = 1; optional group Inner = 2 { optional string id = 1; } }""")},
        ["matrix.Unreached.id label = 2", "matrix.Unreached.inner type = 10"],
        IN, SUPPORTED + " (inert outside the bound closure)"),
    "proto2_extension": Case(
        {"case.proto": case(P2, """message Ask { optional string id = 1; extensions 100 to 199; }
message Strict { required string id = 1; }
extend Ask { optional Strict strict = 100; }""")},
        ["matrix.Strict.id label = 2"], "not stated: are extensions part of the closure?",
        "characterization only; acceptance is not approval"),
    "proto3_optional": Case(
        {"case.proto": case(P3, "message Ask { optional string id = 1; string plain = 2; }")},
        ["matrix.Ask.id proto3_optional = 1"], IN, SUPPORTED),
    "proto3_options": Case(
        {"case.proto": OPTIONS_CASE, "opts.proto": OPTS},
        ["case.proto option 50001 = 'file'", "matrix.Ask option 50002 = '\\n\\x01m\\x10\\x02'",
         "matrix.Ask.id option 50003 = 7", "matrix.Ask.pick option 50004 = 1",
         "matrix.Kind option 50005 = 1", "matrix.Kind.KIND_UNSPECIFIED option 50006 = 'zero'",
         "matrix.Probe option 50007 = 'service'", "matrix.Probe.Call option 50008 = 'method'"],
        "custom options refused; option-stripped form in range",
        "full: " + CANDIDATE + "; unbracketed: " + MISLABELLED + "; bare: supported after stripping"),
    "edition2023_default": Case(
        {"case.proto": case(E23, STRING_ASK)}, ["case.proto edition = 1000"], IN, LIBRARY),
    "edition2023_features": Case(
        {"case.proto": case(E23, """enum Kind { option features.enum_type = CLOSED; KIND_UNSPECIFIED = 0; }
message Ask {
  string implicit = 1 [features.field_presence = IMPLICIT];
  Kind kind = 2;
  repeated int32 expanded = 3 [features.repeated_field_encoding = EXPANDED];
  string loose = 4 [features.utf8_validation = NONE];
}""")},
        ["case.proto edition = 1000", "matrix.Kind features.enum_type = 2",
         "matrix.Ask.implicit features.field_presence = 2",
         "matrix.Ask.expanded features.repeated_field_encoding = 2",
         "matrix.Ask.loose features.utf8_validation = 3"], IN, LIBRARY),
    "edition2023_file_features": Case(
        {"case.proto": case(E23, """option features.field_presence = IMPLICIT;
option features.enum_type = CLOSED;
option features.repeated_field_encoding = EXPANDED;
option features.message_encoding = DELIMITED;
enum Kind { KIND_ONE = 1; }
message Inner { string id = 1; }
message Ask {
  string implicit = 1;
  repeated Kind kinds = 2;
  Inner inner = 3;
}""")},
        ["case.proto features.field_presence = 2", "case.proto features.enum_type = 2",
         "case.proto features.repeated_field_encoding = 2", "case.proto features.message_encoding = 2"],
        OUT, BOTH),
    "edition2023_required": Case(
        {"case.proto": case(E23, "message Ask { string id = 1 [features.field_presence = LEGACY_REQUIRED]; }")},
        ["matrix.Ask.id features.field_presence = 3"], OUT, BOTH),
    "edition2023_delimited": Case(
        {"case.proto": case(E23, """message Inner { string id = 1; }
message Ask { Inner inner = 1 [features.message_encoding = DELIMITED]; }""")},
        ["matrix.Ask.inner features.message_encoding = 2"], OUT, BOTH),
    "edition2023_json_legacy": Case(
        {"case.proto": case(E23, "option features.json_format = LEGACY_BEST_EFFORT;\n" + STRING_ASK)},
        ["case.proto features.json_format = 2"], OUT, BOTH),
    "edition2023_cpp_feature": Case(
        {"case.proto": case(E23, "message Ask { string id = 1 [features.(pb.cpp).string_type = STRING]; }",
                            'import "google/protobuf/cpp_features.proto";')},
        ["matrix.Ask.id features.1000 = '\\x10\\x03'"],
        "extension member refused; option-stripped form in range", CANDIDATE + "; also an Editions set"),
    "edition2024_default": Case(
        {"case.proto": case(E24, STRING_ASK)}, ["case.proto edition = 1001"], IN, MISLABELLED),
    "edition2024_visibility": Case(
        {"case.proto": case(E24, """option features.enforce_naming_style = STYLE_LEGACY;
option features.default_symbol_visibility = EXPORT_ALL;
message Ask { dep.Shown shown = 1; Inner inner = 2; }
local message Inner { string id = 1; }
local enum Kind { KIND_UNSPECIFIED = 0; }""", DEP),
         "dep.proto": E24 + "\npackage dep;\nexport message Shown { string id = 1; }\n"},
        ["case.proto edition = 1001", "matrix.Inner visibility = 1", "matrix.Kind visibility = 1",
         "dep.Shown visibility = 2"], IN, MISLABELLED),
    "edition2024_import_option": Case(
        {"case.proto": case(E24, 'message Ask { option (opts.on_message) = { text: "m" }; string id = 1; }',
                            'import option "opts.proto";'), "opts.proto": OPTS},
        ["case.proto option_dependency = 'opts.proto'", "matrix.Ask option 50002 = '\\n\\x01m'"],
        "custom options refused; option-stripped form in range", CANDIDATE + "; also an Editions set"),
    "mixed_proto3_proto2": Case(
        {"case.proto": case(P3, "message Ask { dep.Old old = 1; }", DEP),
         "dep.proto": P2 + "\npackage dep;\nmessage Old { required string id = 1; }\n"},
        ["dep.Old.id label = 2"], "Call out of range, Plain in range", CANDIDATE),
    "mixed_2023_rider": Case(
        {"case.proto": case(P3, STRING_ASK, DEP),
         "dep.proto": E23 + "\npackage dep;\nmessage Unreached { string id = 1; }\n"},
        ["dep.proto edition = 1000"], IN, LIBRARY + " (whole set, though the file is unreached)"),
    "mixed_2024_rider": Case(
        {"case.proto": case(P3, STRING_ASK, DEP),
         "dep.proto": E24 + "\npackage dep;\nmessage Unreached { string id = 1; }\n"},
        ["dep.proto edition = 1001"], IN, MISLABELLED + " (whole set, though the file is unreached)"),
    "mixed_2023_root": Case(
        {"case.proto": case(E23, "message Ask { dep.Kind kind = 1; modern.Thing thing = 2; }",
                            DEP + '\nimport "modern.proto";'),
         "dep.proto": P2 + "\npackage dep;\nenum Kind { KIND_A = 1; }\n",
         "modern.proto": P3 + "\npackage modern;\nmessage Thing { optional string id = 1; }\n"},
        ["case.proto edition = 1000", "modern.Thing.id proto3_optional = 1"], IN, LIBRARY),
    "public_one_hop": Case(
        {"case.proto": case(P3, "message Ask { far.Thing thing = 1; }", DEP),
         "dep.proto": P3 + '\nimport public "far.proto";\n',
         "far.proto": P3 + "\npackage far;\nmessage Thing { string id = 1; }\n"},
        ["dep.proto public_dependency = 0"], IN, SUPPORTED),
    "public_two_hop": Case(
        {"case.proto": case(P3, "message Ask { far.Thing thing = 1; }", DEP),
         "dep.proto": P3 + '\nimport public "mid.proto";\n',
         "mid.proto": P3 + '\nimport public "far.proto";\n',
         "far.proto": P3 + "\npackage far;\nmessage Thing { string id = 1; }\n"},
        ["dep.proto public_dependency = 0", "mid.proto public_dependency = 0"], IN, MISLABELLED),
}
# Compiled a second time with --retain_options, which has to show these.
RETAINED = {"edition2024_visibility": [
    "case.proto features.enforce_naming_style = 2", "case.proto features.default_symbol_visibility = 1"]}
# Also written without `[extension]` members, and with all but the structural options gone.
STRIPPED = {"proto3_options"}
STRUCTURAL = {"mapEntry", "packed", "allowAlias"}

# Schemas protoc has to reject, and text its diagnostic has to contain (any case).
REJECTED = {
    "proto3_required": ({"case.proto": case(P3, "message Ask { required string id = 1; }")}, "required"),
    "proto3_group": ({"case.proto": case(P3, "message Ask { optional group Inner = 1 {} }")}, "group"),
    "proto3_features": (
        {"case.proto": case(P3, "message Ask { string id = 1 [features.field_presence = EXPLICIT]; }")}, "features"),
    "proto3_closed_enum": (
        {"case.proto": case(P3, "message Ask { dep.Kind kind = 1; }", DEP),
         "dep.proto": P2 + "\npackage dep;\nenum Kind { KIND_A = 1; }\n"}, "enum"),
    "edition_required_label": ({"case.proto": case(E23, "message Ask { required string id = 1; }")}, "required"),
    "edition_optional_label": ({"case.proto": case(E23, "message Ask { optional string id = 1; }")}, "optional"),
    "edition_group": ({"case.proto": case(E23, "message Ask { group Inner = 1 {} }")}, "group"),
    "edition_packed": ({"case.proto": case(E23, "message Ask { repeated int32 n = 1 [packed = true]; }")}, "packed"),
    "edition2023_naming_feature": (
        {"case.proto": case(E23, "option features.enforce_naming_style = STYLE_LEGACY;\n" + STRING_ASK)}, "2024"),
    "edition2024_bad_name": (
        {"case.proto": case(E24, STRING_ASK + "\nmessage bad_name {}")}, "bad_name"),
    "edition2024_local_import": (
        {"case.proto": case(E24, "message Ask { dep.Hidden hidden = 1; }", DEP),
         "dep.proto": E24 + "\npackage dep;\nlocal message Hidden { string id = 1; }\n"}, "dep.hidden"),
    "edition_unknown": ({"case.proto": case('edition = "2099";', STRING_ASK)}, "2099"),
    "unknown_option": ({"case.proto": case(P3, 'option nope = "x";\n' + STRING_ASK)}, "nope"),
    "unknown_custom_option": ({"case.proto": case(P3, 'option (nope) = "x";\n' + STRING_ASK)}, "nope"),
    "unknown_feature": ({"case.proto": case(E23, "option features.nope = X;\n" + STRING_ASK)}, "nope"),
    "import_not_transitive": (
        {"case.proto": case(P3, "message Ask { far.Thing thing = 1; }", DEP),
         "dep.proto": P3 + '\nimport "far.proto";\n',
         "far.proto": P3 + "\npackage far;\nmessage Thing { string id = 1; }\n"}, "not imported"),
}

# --------------------------------------------------------------------------- wire reader


def varint(data, at):
    value = shift = 0
    while True:
        byte = data[at]
        at += 1
        value |= (byte & 0x7F) << shift
        if byte < 0x80:
            return value, at
        shift += 7


class Message:
    """Field number -> [(value, raw key and value bytes)], from the wire alone."""

    def __init__(self, data):
        self.fields = {}
        at = 0
        while at < len(data):
            start = at
            key, at = varint(data, at)
            wire = key & 7
            if wire == 0:
                value, at = varint(data, at)
            elif wire in (1, 2, 5):
                size, at = varint(data, at) if wire == 2 else (8 if wire == 1 else 4, at)
                value, at = data[at:at + size], at + size
            else:
                raise ValueError(f"wire type {wire} at byte {start}")
            if at > len(data):
                raise ValueError(f"truncated field at byte {start}")
            self.fields.setdefault(key >> 3, []).append((value, data[start:at]))

    def all(self, number):
        return [value for value, _ in self.fields.get(number, [])]

    def one(self, number, default=0):
        return (self.all(number) or [default])[-1]

    def text(self, number):
        return self.one(number, b"").decode()

    def nested(self, number):
        return [Message(value) for value in self.all(number)]


# --------------------------------------------------------------------------- facts

# The `features` field of each options message, and FeatureSet's own fields.
FEATURES = {"file": 50, "message": 12, "field": 21, "oneof": 1, "enum": 7, "value": 2,
            "service": 34, "method": 35, "range": 50}
FEATURE = {1: "field_presence", 2: "enum_type", 3: "repeated_field_encoding", 4: "utf8_validation",
           5: "message_encoding", 6: "json_format", 7: "enforce_naming_style", 8: "default_symbol_visibility"}
# What prost-types 0.14.6 has no field for, so what a typed round trip has to lose.
UNTYPED = {"edition", "option_dependency", "visibility", "features", "custom"}


def facts(data):
    """Counter of (category, "where what = value", raw hex) outside google/protobuf/*."""
    found = collections.Counter()

    def add(category, where, what, owner, number):
        for value, raw in owner.fields.get(number, []):
            shown = ascii(value.decode("latin-1")) if isinstance(value, bytes) else value
            found[category, f"{where} {what} = {shown}", raw.hex()] += 1

    def options(level, where, owner, number):
        merged = Message(b"".join(owner.all(number)))
        for field in merged.fields:
            if field == FEATURES[level]:
                features = Message(b"".join(merged.all(field)))
                for item in features.fields:
                    add("features", where, f"features.{FEATURE.get(item, item)}", features, item)
            else:
                add("custom" if field >= 1000 else "option", where, f"option {field}", merged, field)

    def field(scope, item):
        name = f"{scope}.{item.text(1)}"
        add("label", name, "label", item, 4)
        add("type", name, "type", item, 5)
        add("proto3_optional", name, "proto3_optional", item, 17)
        options("field", name, item, 8)

    def enum(scope, item):
        name = f"{scope}.{item.text(1)}"
        add("visibility", name, "visibility", item, 6)
        options("enum", name, item, 3)
        for value in item.nested(2):
            options("value", f"{name}.{value.text(1)}", value, 3)

    def message(scope, item):
        name = f"{scope}.{item.text(1)}"
        add("visibility", name, "visibility", item, 11)
        options("message", name, item, 7)
        for inner in item.nested(2) + item.nested(6):
            field(name, inner)
        for inner in item.nested(3):
            message(name, inner)
        for inner in item.nested(4):
            enum(name, inner)
        for inner in item.nested(5):
            options("range", f"{name}.extensions", inner, 3)
        for inner in item.nested(8):
            options("oneof", f"{name}.{inner.text(1)}", inner, 2)

    for file in Message(data).nested(1):
        path, package = file.text(1), file.text(2)
        if path.startswith("google/protobuf/"):
            continue
        add("syntax", path, "syntax", file, 12)
        add("edition", path, "edition", file, 14)
        add("public_dependency", path, "public_dependency", file, 10)
        add("option_dependency", path, "option_dependency", file, 15)
        options("file", path, file, 8)
        for item in file.nested(4):
            message(package, item)
        for item in file.nested(5):
            enum(package, item)
        for item in file.nested(7):
            field(package, item)
        for item in file.nested(6):
            name = f"{package}.{item.text(1)}"
            options("service", name, item, 3)
            for method in item.nested(2):
                options("method", f"{name}.{method.text(1)}", method, 4)
    return found


def missing(data, wanted):
    texts = {text for _, text, _ in facts(data)}
    return [text for text in wanted if text not in texts]


# --------------------------------------------------------------------------- canonical JSON

FIXED = {1: "d", 2: "f", 6: "Q", 7: "I", 15: "i", 16: "q"}
WIDE = {3, 4, 6, 16, 18}  # 64-bit integers are JSON strings


class Schema:
    """Names from protoc's bundled descriptor.proto, then from the set being written."""

    def __init__(self, *sets):
        self.messages, self.enums, self.omitted = {}, {}, []
        for data in sets:
            for file in Message(data).nested(1):
                package = file.text(2)
                self.load("." + package if package else "", file, 4, 5, 7)

    def load(self, scope, owner, messages, enums, extensions):
        for item in owner.nested(enums):
            values = self.enums[f"{scope}.{item.text(1)}"] = {}
            for value in item.nested(2):
                values.setdefault(signed(value.one(2)), value.text(1))
        for item in owner.nested(extensions):
            name = f"[{(scope + '.' + item.text(1))[1:]}]"
            self.messages.setdefault(item.text(2), {})[item.one(3)] = (name, item)
        for item in owner.nested(messages):
            name = f"{scope}.{item.text(1)}"
            known = self.messages.setdefault(name, {})
            for field in item.nested(2):
                known[field.one(3)] = (field.text(10), field)
            self.load(name, item, 3, 4, 6)

    def json(self, kind, data):
        out = {}
        for number, found in Message(data).fields.items():
            if number not in self.messages[kind]:
                self.omitted.append(f"{kind[1:]} field {number}")
                continue
            name, field = self.messages[kind][number]
            values, repeated = [value for value, _ in found], field.one(4) == 3
            if field.one(5) == 11:
                parts = values if repeated else [b"".join(values)]
                items = [self.json(field.text(6), part) for part in parts]
            else:
                items = [item for value in values for item in self.scalars(field, value)]
            out[name] = items if repeated else items[-1]
        return out

    def scalars(self, field, value):
        kind = field.one(5)
        if kind == 9:
            return [value.decode()]
        if kind == 12:
            return [base64.b64encode(value).decode()]
        if kind in FIXED:
            items = [item for item, in struct.iter_unpack("<" + FIXED[kind], value)]
        elif isinstance(value, bytes):  # packed
            items, at = [], 0
            while at < len(value):
                item, at = varint(value, at)
                items.append(item)
        else:
            items = [value]
        if kind == 8:
            return [bool(item) for item in items]
        if kind in (17, 18):
            items = [(item >> 1) ^ -(item & 1) for item in items]
        elif kind in (3, 5, 14):
            items = [signed(item) for item in items]
        if kind == 14:
            return [self.enums[field.text(6)].get(item, item) for item in items]
        return [str(item) for item in items] if kind in WIDE else items


def signed(value):
    return value - (1 << 64) if value >> 63 else value


def unbracketed(value):
    if isinstance(value, dict):
        return {name: unbracketed(item) for name, item in value.items() if not name.startswith("[")}
    return [unbracketed(item) for item in value] if isinstance(value, list) else value


def bare(value):
    if isinstance(value, list):
        return [bare(item) for item in value]
    if not isinstance(value, dict):
        return value
    out = {name: bare(item) for name, item in value.items() if name != "options"}
    kept = {name: item for name, item in value.get("options", {}).items() if name in STRUCTURAL}
    return {**out, "options": kept} if kept else out


# --------------------------------------------------------------------------- commands


def protoc(args, work, files, output, *flags):
    work.mkdir(parents=True, exist_ok=True)
    for name, text in files.items():
        (work / name).write_text(text)
    include = [f"-I{args.include.resolve()}"] if args.include else []
    return subprocess.run(
        [args.protoc, "-I.", *include, "--include_imports", *flags,
         f"--descriptor_set_out={output}", "case.proto"],
        cwd=work, capture_output=True, text=True, check=False)


def make(args):
    found = shutil.which(args.protoc)
    if not found:
        sys.exit(f"no protoc at {args.protoc}")
    args.protoc = str(pathlib.Path(found).absolute())
    out = args.out.resolve()
    if out.exists() and any(out.iterdir()):
        sys.exit(f"{out} is not empty; stale evidence is not reused")
    out.mkdir(parents=True, exist_ok=True)
    version = subprocess.run([args.protoc, "--version"], capture_output=True, text=True, check=True)
    print(version.stdout.strip())

    base = out / "descriptor.binpb"
    run = protoc(args, out / "src" / "descriptor",
                 {"case.proto": P2 + '\nimport "google/protobuf/descriptor.proto";\n'}, base)
    if run.returncode:
        sys.exit(f"cannot compile the bundled descriptor.proto; try --include\n{run.stderr}")
    failures = []

    print("\n== accepted by protoc")
    for name, item in CASES.items():
        output = out / f"{name}.binpb"
        run = protoc(args, out / "src" / name, item.files, output)
        if run.returncode:
            failures.append(f"{name}: protoc rejected it: {run.stderr.strip()}")
            continue
        data = output.read_bytes()
        absent = missing(data, item.must)
        failures += [f"{name}: protoc's bytes lack {text!r}" for text in absent]
        print(f"{name}: {len(data)} bytes")
        for category, text, raw in facts(data):
            if text in item.must or category in UNTYPED | {"syntax"}:
                print(f"    {text}  [{raw}]")

        schema = Schema(base.read_bytes(), data)
        content = schema.json(".google.protobuf.FileDescriptorSet", data)
        forms = {"": content}
        if name in STRIPPED:
            forms.update({".unbracketed": unbracketed(content), ".bare": bare(content)})
        for suffix, form in forms.items():
            (out / f"{name}{suffix}.json").write_text(json.dumps(form))
        for text in sorted(set(schema.omitted)):
            print(f"    NOT IN THE JSON FORM (no declaration in the set): {text}")

        if name in RETAINED:
            retained = out / f"{name}.retained.binpb"
            run = protoc(args, out / "src" / name, item.files, retained, "--retain_options")
            if run.returncode:
                failures.append(f"{name}: --retain_options: {run.stderr.strip()}")
                continue
            kept = retained.read_bytes()
            failures += [f"{name}: --retain_options lacks {text!r}" for text in missing(kept, RETAINED[name])]
            for _, text, raw in facts(kept) - facts(data):
                print(f"    only with --retain_options (dropped by protoc, not by prost): {text}  [{raw}]")

    print("\n== rejected by protoc")
    for name, (files, needle) in REJECTED.items():
        run = protoc(args, out / "src" / f"rejected_{name}", files, out / f"rejected_{name}.binpb")
        lines = run.stderr.strip().splitlines()
        if not run.returncode:
            failures.append(f"{name}: protoc accepted a negative control")
        elif needle not in run.stderr.lower():
            failures.append(f"{name}: rejected without naming {needle!r}: {run.stderr.strip()}")
        print(f"{name}: " + next((line for line in lines if needle in line.lower()), "UNEXPECTED"))

    (out / "cases.txt").write_text("".join(f"{name}\n" for name in CASES))
    return failures


def tally(lost):
    counts = collections.Counter(category for category, _, _ in lost.elements())
    return ", ".join(f"{category} x{count}" for category, count in sorted(counts.items())) or "nothing"


def report(args):
    failures = []
    for name, item in CASES.items():
        def read(suffix):
            return (args.out / (name + suffix)).read_bytes()

        try:
            data, typed, dynamic = read(".binpb"), read(".prost.binpb"), read(".dynamic.binpb")
            pool = read(".pool.txt").decode()
            answers = {form: read(f"{form}.adapter.txt").decode()
                       for form in ["", *([".unbracketed", ".bare"] if name in STRIPPED else [])]}
            pooled = read(".reflect.binpb") if pool == "built" else None
        except FileNotFoundError as error:
            failures.append(f"{name}: {error.filename} is missing; run make, then the ignored Rust test")
            continue
        before = facts(data)
        untyped = collections.Counter({fact: n for fact, n in before.items() if fact[0] in UNTYPED})

        lost = before - facts(typed)
        if lost != untyped or facts(typed) - before:
            failures.append(f"{name}: prost-types lost {tally(lost)}; expected {tally(untyped)}")
        # Known fields are re-encoded in number order, so compare content, not order.
        same = sorted(dynamic) == sorted(data) and facts(dynamic) == before
        if not same:
            failures.append(f"{name}: DynamicMessage changed the bytes")
        if pooled is not None:
            gone = before - facts(pooled)
            pool = f"built from binary; loses {tally(gone)}"
            if gone:
                failures.append(f"{name}: the prost-reflect pool lost {tally(gone)}")
        for form, answer in answers.items():
            if answer.startswith("accepted") and untyped and form != ".bare":
                failures.append(f"{name}{form}: FALSE SUPPORT: accepted while losing {tally(untyped)}")

        print(f"\n{name}\n  protoc          accepted")
        print(f"  prost-types     loses {tally(lost)}")
        print(f"  DynamicMessage  {'keeps every byte' if same else 'CHANGED'}")
        print(f"  prost-reflect   {pool}")
        for form, answer in answers.items():
            print(f"  adapter{form or ' '}  {answer}")
        print(f"  candidate       {item.candidate}\n  reading         {item.verdict}")
    return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("make", "report"):
        command = commands.add_parser(name)
        command.add_argument("--out", type=pathlib.Path, required=True)
        if name == "make":
            command.add_argument("--protoc", required=True)
            command.add_argument("--include", type=pathlib.Path, help="directory holding google/protobuf/*.proto")
    args = parser.parse_args()
    failures = make(args) if args.command == "make" else report(args)
    print(f"\n{len(failures)} mismatch(es)")
    for failure in failures:
        print(f"MISMATCH {failure}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
