# Invocation tests

Consumer tests for the built invocation modules in
`packages/typescript/dist/invocation/`. Nothing here is a copy of production
code. The TypeScript sources import the SDK by relative path through the
test-only barrel `test/sdk.ts`, which re-exports private dist modules for
white-box cases. The only test-owned helpers are two fixtures:

- `test/loopback.ts`: the in-memory frame exchange (`loopback`), kept from the
  trial's `carrier.ts`.
- `test/routing.ts`: the synthetic routing view (`admitInterface`), kept from the
  trial's `document.ts`. It is not a conformance check.

`ServeOptions.admit` is required, so every serving fixture passes
`HOST = { admit: admitInterface }` (from `test/lanes.ts`) explicitly. The
negative serving cases keep their own `admit` or add `HOST`, so each one fails
for the reason it names and not because admission is missing.

## Commands

Run these from `packages/typescript/` after `npm run build:wasm` and
`npm run build`. Each test host initializes the SDK for invocation JSON.
The suite and TCP runner load fixtures that parse JSON only after initialization.

| Purpose                                            | Command                                              |
| -------------------------------------------------- | ---------------------------------------------------- |
| Whole package, including these tests               | `npm test`                                           |
| These tests only                                   | `node --test test/invocation.test.mjs`               |
| Unit and lane suite, standalone, optional filter   | `node test/invocation/test/run.ts [filter]`          |
| TCP loopback, standalone, optional filter          | `node test/invocation/net/tcp-loopback.ts [filter]`  |
| Retention control, optional, its own fresh process | `node --expose-gc test/invocation/net/retention.mjs` |
| Strict type check only (emits nothing)             | `npx tsc -p test/invocation/tsconfig.json`           |
| Strict type check of the TCP test                  | `npx tsc -p test/invocation/tsconfig.net.json`       |
| Browser and Worker build                           | `npx tsc -p test/invocation/tsconfig.browser.json`   |

`test/invocation.test.mjs` does the following:

1. Type-checks both projects strictly with the TypeScript API, against the
   `dist/invocation/*.d.ts` declarations.
2. Runs the suite (at least 211 cases) in-process, with one `node:test`
   subtest per case.
3. Runs the TCP test (at least 11 cases) in a child process. If 127.0.0.1
   cannot be bound, it skips this step.
4. Checks that `dist/invocation` exports neither `loopback` nor
   `admitInterface`.
5. Checks `@openbindings/sdk/invocation`, if `package.json` exports it. It
   must export exactly the values `src/invocation.ts` does, `interfaceView`
   included, each identical to a value from `dist/invocation/*.js` (the module
   list includes `proven.js`), and none of the scanner, frame codecs or
   fixtures may appear in it.

The runner emits no files and writes nothing to `dist/`.

## What these tests show, and what they do not

The suite exercises the invocation lifecycle, selection, frames and serving
against the built modules. Its routing view is the synthetic `admitInterface`,
not a proof, so it says nothing about conformance. Real proofs are covered
beside it, outside this directory:

- `test/invocation-proven.test.mjs`: `interfaceView` over real core proofs
  (ordinary and explicit assessment, local and supplied references), delegation to a
  host that proves the text itself, and owner release.
- `test/invocation-example.test.mjs`: the README example, run through the
  package's own entries (prove, `interfaceView`, local routing, delegation,
  explicit cancellation, terminal status, exact values), and a check that the
  README block matches it byte for byte.

The package README's "Invocation candidate" section states the
responsibilities these tests assume: the proof establishes conformance of the
text only; the host proves the peer's text again in `admit`, bounds it and owns
what `admit` creates; neither invoker validates values against schemas. The
frame scanner (`exact-json.ts`) is a private wrapper over the Rust JSON parser.
Acceptance (`"accepted"`, `RemoteInputEvidence.written`) is not delivery.
JavaScript has no drop, so a test that starts an attempt must read it to its
terminal, abandon or cancel it, and a serving exchange ends only by its
terminal frame, carrier closure or an aborted `end.signal`.

Transport evidence: `test/loopback.ts`, the proven test and the example use
synthetic in-memory carriers that never lose, reorder, delay or split frames.
`net/tcp-loopback.ts` uses real sockets on 127.0.0.1 with test-only framing and
a test-only pause deadline. No shipped carrier exists, and no WebSocket,
`fetch`, `MessagePort` or cross-host transport is tested.

## Browser and Workers

`tsconfig.browser.json` emits the `.js` files next to their `.ts` sources, in
`test/` and `harness/`. That keeps the relative path to the SDK
(`../../../dist/invocation/*.js`) the same in the sources and in the output.

- **Browser:** serve `packages/typescript/` over HTTP with any static server,
  then open `/test/invocation/harness/browser.html` (`?filter=text` selects
  cases). Keep `dist/wasm/` available for the SDK's module-relative fetch.
  The results go to `#results`, and its `data-status` ends as
  `passed` or `failed`.
- **Dedicated Worker:** load `harness/browser.js` as a module worker and call
  `runInBrowser(filter)`. It runs automatically only when a `document`
  exists.
- **Cloudflare Workers / workerd:** use `harness/worker.ts` as the module
  entry. Bundle `@openbindings/sdk/core.wasm` as a compiled module using the
  `CompiledWasm` rule in [the example configuration](../../examples/wrangler.jsonc).
  The suite initializes the SDK inside the request before loading fixtures.
  Use `GET /?filter=text&text` for a text report.
- **Cleanup:** delete the emitted `*.js` files under `test/invocation/test`
  and `test/invocation/harness`. No hand-written `.js` lives there.

## Portability gaps

- **Node:** the runner and the standalone commands need Node type stripping.
  It is on by default across the package's engines range, and Node 22 prints
  an ExperimentalWarning. With `--no-experimental-strip-types` the runner
  fails rather than skips.
- **Private modules:** the white-box imports in `test/sdk.ts`, `routing.ts`
  and `loopback.ts` need `dist/invocation/*.d.ts` to keep those exports. The
  package build uses `stripInternal`, so tagging any of them `@internal`
  breaks the type check.
- **Public subpath:** the check resolves `@openbindings/sdk/invocation` through
  the package's own `exports` (a self-reference), so it covers the built entry
  in this checkout, not an installed or published package. It skips only if
  `package.json` stops exporting `./invocation`.
- **TCP:** the TCP test needs `node:net` and a bindable 127.0.0.1. It is
  timing-sensitive: the host pause deadline is 500 ms and cleanup bounds are
  2 s.
- **Retention:** `net/retention.mjs` is a heuristic heap and abort-listener
  control. It is not part of `npm test`, it is not type-checked (plain
  JavaScript, outside `tsconfig.net.json`) and it needs `--expose-gc`. It
  loads the SDK through `test/sdk.ts`, so it also needs type stripping. Exit
  status: 0 nothing retained, 1 retention or a listener failure, 2
  inconclusive or not runnable. It can take up to 120 s.
- **Untested hosts:** `npm test` does not run the browser, dedicated Worker
  or workerd entries, and none of them has been run.
- **Formatting:** `format:check` expands `test/*` into this directory. These
  sources are not Prettier-formatted, and any emitted `.js` would be
  checked too.
- **Timeouts:** each harness case times out after 5 s.
