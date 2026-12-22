# Relative type names behind public imports

`relative_names.rs` checks which message a type name without a leading dot binds to. In one
valid case it binds to the **wrong type with no error**.

## Known limitation

`case.proto` (package `shop.cart`) refers to `Thing`. Two messages are visible to it:

| Candidate | How `case.proto` sees it |
| --- | --- |
| `shop.cart.Thing { note = 1 }` | imports `dep`, which publicly imports `mid`, which publicly imports `far` |
| `shop.Thing { note = 2 }` | imports `outer` directly |

Public imports are transitive and the innermost scope wins, so `Thing` should mean
`shop.cart.Thing`. prost-reflect 0.16.5 misses the second public import and binds
`shop.Thing`. The request then carries `note` as field 2 instead of field 1, and a peer
using the correct schema does not read it as `note`.

The tests see the same result from the adapter and from prost-reflect alone. They cover
message references in embedded descriptor sets: a field type and a method input.

## Why `protoc` output typically fails visibly instead

`protoc` resolves names itself and writes them fully qualified, with a leading dot. Here it
would write `.shop.cart.Thing`. That name cannot fall back to `shop.Thing`, so when the
library misses the import it refuses the set instead of binding another type. The silent case
needs a set that still holds relative names, such as one built by hand or by another tool,
and an outer type that also matches.

## Workarounds

| Change to the descriptor set | Effect | Tradeoff |
| --- | --- | --- |
| Generate it with `protoc`, or otherwise fully qualify the intended type | Never binds a different type | Behind two public imports the set is currently refused, so no binding from that source works |
| Also import the declaring file directly from the file that uses the type | The intended type binds, with either spelling | The schema source gains an import that should be redundant |

Either change can alter the bytes sent if the set binds the wrong type today: `note` moves
from field 2 to field 1. Check which type the peer expects before changing a set in use.

## Repeat

From the adapter directory (`experiments/grpc/adapter`), with `protoc` on `PATH`:

```sh
cargo test --locked --test relative_names
cargo test --locked --test relative_names -- --ignored
```

The first command should pass and report one ignored test. The second runs only that test,
which asserts the correct answer, so it should **fail** while the limitation exists.
Reformatted, its values for the `Call` and `Take` requests are:

```text
                     Call                                Take
adapter              shop.Thing [12, 03, 12, 01, 61]       shop.Thing [12, 01, 61]
prost-reflect alone  shop.Thing [12, 03, 12, 01, 61]       shop.Thing [12, 01, 61]
correct              shop.cart.Thing [12, 03, 0a, 01, 61]  shop.cart.Thing [0a, 01, 61]
```

Any other failure is a different problem.

## What the tests cover

| Name | How `shop.cart.Thing` is reached | Accepted result |
| --- | --- | --- |
| `Thing` | direct import, one public import, or two public paths to `mid` | `shop.cart.Thing` |
| `Thing` | hidden by a private import | `shop.Thing` |
| `.shop.cart.Thing` | direct import | `shop.cart.Thing` |
| `.shop.Thing` | two public imports | `shop.Thing` |
| `.shop.cart.Thing`, `cart.Thing`, or `Thing` without `outer` imported | two public imports | `shop.cart.Thing` or a refusal |
| `Thing` with `outer` imported | two public imports | `shop.cart.Thing` (ignored; fails today) |

No test requires the wrong binding. Enum names, extendees, nested types, reflected sets and
import cycles are not covered.
