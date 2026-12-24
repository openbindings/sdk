# Two independent answers

| File | What it is |
| --- | --- |
| `protos/` | Schemas in proto2, proto3, Editions 2023 and 2024, and one that mixes them |
| `set.binpb` | protoc 33.4's descriptor set of all of them |
| `cases.txt` | A message type, a direction, and a JSON value or the hexadecimal of an encoded message |
| `oracle.cc`, `go/` | One program each for protobuf C++ 33.4 and protobuf Go 1.36.12, both reading the same two files |
| `answers.txt` | What each said: the bytes, the JSON value, `refused`, or `aborts` when the process ended |
| `kind-rows.txt` | The rows of the kind's own corpus on schemas, input and output, made by `kind_rows.py CONFORMANCE` from revision `b9ff3cc` of its draft |
| `decided.txt` | The answer this adapter gives where the two differ, or where it departs from both, and why |

`src/protojson_oracle.rs` runs every case. To make the answers again, from this directory:

```sh
protoc -Iprotos -I/opt/homebrew/include --include_imports -o set.binpb protos/*.proto
bash build.sh /tmp/oracle && /tmp/oracle set.binpb cases.txt > /tmp/cpp.txt
(cd go && GOPROXY=off go run . ../set.binpb ../cases.txt) > /tmp/go.txt
python3 merge.py cases.txt /tmp/cpp.txt /tmp/go.txt > answers.txt
```

`oracle --build SET` and `go run . --build SET` say only whether a descriptor set is valid.

`src/google_protobuf.binpb` is what `protoc --include_imports` makes of the files under `google/protobuf/` in
protobuf's own include folder. `descriptor.proto` (sha256 `f46ec56f...e0a3`), `any.proto`, `struct.proto` and
`field_mask.proto` are those of v35.0, the rest those of 33.4.
