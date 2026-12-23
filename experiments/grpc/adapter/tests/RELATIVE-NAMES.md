# Relative type names behind public imports

`relative_names.rs` checks which message a type name without a leading dot binds to.

`case.proto` (package `shop.cart`) refers to `Thing`. Two messages are visible to it:

| Candidate | How `case.proto` sees it |
| --- | --- |
| `shop.cart.Thing { note = 1 }` | imports `dep`, which publicly imports `mid`, which publicly imports `far` |
| `shop.Thing { note = 2 }` | imports `outer` directly |

Public imports are transitive and the innermost scope wins, so `Thing` means `shop.cart.Thing`.
prost-reflect 0.16.5 alone misses the second public import and binds `shop.Thing` with no error, so
`note` would travel as field 2 instead of field 1. The adapter makes visible files direct imports
first (`src/imports.rs`), and binds the correct message.

| Name | How `shop.cart.Thing` is reached | Result |
| --- | --- | --- |
| `Thing` | direct import, one or two public imports, or two public paths to `mid` | `shop.cart.Thing` |
| `Thing` | hidden by a private import | `shop.Thing` |
| `.shop.cart.Thing` | direct import or two public imports | `shop.cart.Thing` |
| `cart.Thing`, or `Thing` without `outer` imported | two public imports | `shop.cart.Thing` |
| `.shop.Thing` | two public imports | `shop.Thing` |

`enum_values.rs` covers enum names. Extendees and nested types are not covered.
