# Independent gRPC peer

A grpc-go 1.82.1 server for the adapter's tests, built with Go 1.25.13. grpc-go answers
every call. The handlers only follow a script that the call names in its metadata, and the
server writes down what it saw: each call, each message, how the call ended. With `-raw` it
writes HTTP/2 frames by hand, for answers grpc-go would never give. [main.go](main.go) and
[raw.go](raw.go) list the scripts and the events.

With `-cases` it serves one of the kind's conformance cases, over TLS or not: the test tells
it the case on standard input, and it does each step in frames of its own. It answers
reflection from the case's schema. [cases.go](cases.go) lists what it takes and writes.

It listens on 127.0.0.1 only and ends when its standard input ends, or after two minutes.

```sh
cd experiments/grpc/go-peer
GOTOOLCHAIN=local GOWORK=off GOPROXY=off GOSUMDB=off CGO_ENABLED=0 go build -o "$TRAFFIC_PEER" .
cd ../adapter
cargo test --offline --test go_peer
cargo test --offline --test slow_reader -- --nocapture --test-threads 1
```

The `go` on the path must be 1.25.13. `TRAFFIC_PEER` names the built program. Without it the tests build it themselves with the
same settings. They never skip: no Go tool, no pass. `TRAFFIC_PEER_LIE` (`drop`, `dup`,
`swap`, `ok`, `recode`, `mute`) makes the peer misbehave, and the tests must then fail.
[stream_faults.py](../adapter/stream_faults.py) checks that, and puts faults into the adapter for the
same tests.

`trafficpb` is generated from [traffic.proto](traffic.proto) by protoc 33.4 with
protoc-gen-go 1.36.11 and protoc-gen-go-grpc 1.6.1. No binary is committed.
