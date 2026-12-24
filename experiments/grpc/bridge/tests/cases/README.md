# The kind's conformance cases

`kind/` is a copy of `binding-specs/grpc/conformance` of openbindings/spec at `080a1ea`
(501 cases). Copy the files again when the kind's text moves on; nothing in them is changed
here, and the counts in `main.rs` have to follow.

```sh
cargo test --test cases                       # all, about a minute
cargo test --test cases -- G-079 G-080        # only these
CASES_AS_WRITTEN=1 cargo test --test cases    # the adapter gets .proto text as it stands
```

The tests need protoc 33.4 and the `go` of the [independent server](../../../go-peer/README.md)
on the path. Each case ends as met, not met with the reason and the
server's record, declined by the evaluator, or not run with the reason. `../../case_faults.py`
puts faults into the adapter and the bridge that single cases must notice.
