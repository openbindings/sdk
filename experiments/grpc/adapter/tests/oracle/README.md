# Independent answers

| File | What it is |
| --- | --- |
| `protos/` | Schemas in proto2, proto3, Editions 2023 and 2024, one that mixes them, and one of message sets |
| `set.binpb` | protoc 33.4's descriptor set of all of them |
| `cases.txt` | A message type, a direction, and a JSON value or the hexadecimal of an encoded message |
| `oracle.cc`, `go/` | One program each for protobuf C++ 33.4 and protobuf Go 1.36.12, reading the same two files |
| `answers.txt` | What C++ and Go said, a column each: the bytes, the JSON value, `refused`, or `aborts` when the process ended |
| `kind-rows.txt` | The rows of the kind's own corpus on schemas, input and output, made by `kind_rows.py CONFORMANCE` from revision `1f67779` of its draft |
| `decided.txt` | The answer this adapter gives where the two differ or it departs from both, and why |

`src/protojson_oracle.rs` runs every case. To make the answers again, from this directory:

```sh
protoc -Iprotos -I/opt/homebrew/include --include_imports -o set.binpb protos/*.proto
bash build.sh /tmp/oracle && /tmp/oracle set.binpb cases.txt > /tmp/cpp.txt
(cd go && GOPROXY=off go run -tags protolegacy . ../set.binpb ../cases.txt) > /tmp/go.txt
python3 merge.py cases.txt /tmp/cpp.txt /tmp/go.txt > answers.txt
```

`oracle --build SET` and `go run . --build SET` say only whether a descriptor set is valid.

Without the tag `protolegacy`, Go reads no message set and refuses the whole file that declares one.

`src/google_protobuf.binpb` is what `protoc --include_imports` makes of the 16 files protobuf v35.0 has under
`google/protobuf/` for users (GRPC-D-11), whose digests are in the kind's `AUTHORITY-PINS.json`.
