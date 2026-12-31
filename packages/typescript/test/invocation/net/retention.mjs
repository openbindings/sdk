/**
 * Optional Node-only memory control for per-frame retention while one exchange stays open,
 * from packages/typescript after `npm run build`, always in a fresh process:
 *
 *   node --expose-gc test/invocation/net/retention.mjs
 *
 * It runs the built SDK through the test-only barrel `../test/sdk.ts` (Node type stripping,
 * see ../README.md), so it measures dist/invocation and nothing reimplemented. Every serving
 * host is given the synthetic admission `{ admit: admitInterface }`, as `HOST` in
 * ../test/lanes.ts does, because `ServeOptions.admit` is required.
 *
 * Each scenario keeps one exchange open across WINDOWS windows of ITEMS unique values
 * (fresh 1 KiB one-byte strings). At the end of every window, while the exchange is open
 * and idle, heap use is sampled before and after forced GC; the exchange ends only after
 * the last window. Retained growth is the post-GC heapUsed slope per item from the first
 * to the last window checkpoint (the first window absorbs warm-up). The scenarios cover
 * both directions on both sides: the delegate (remote.js) reading outputs and writing
 * inputs, the serving host (serve.js) reading inputs and writing outputs, and an echo
 * through delegate > loopback > serving host.
 *
 * No verdict threshold is fixed in advance. Two controls are measured first in this
 * process with the same windows: one Promise.race per item against a single pending
 * promise (the smallest retention of the kind under test) and the same race against a
 * fresh pending promise per item (collectable). A scenario "retains" when its slope is
 * at or above the midpoint of the two control slopes. If the positive control is not
 * clearly above the noise (more than twice the negative control's magnitude), the run is
 * inconclusive. Listener counts on the abort signals the library subscribes to are
 * checked at every checkpoint: they must not change from window to window, must stay
 * within one pending read and write per hop, and must be zero once the exchange ended.
 *
 * Bounds: the whole run stops after TIME_LIMIT_MS, and once RSS grows by more than
 * MEMORY_FACTOR times the bytes of all values one scenario carries (a safety stop, not a
 * verdict). Exit status: 0 nothing retained, 1 retention, a failed listener assertion, an
 * unhandled rejection or a bound hit, 2 inconclusive or not runnable.
 */
import { getEventListeners } from "node:events";

/** Values per window (5,000 to 15,000). */
const ITEMS = 10_000;
/** Windows per scenario; growth is measured over all but the first. */
const WINDOWS = 3;
/** One-byte characters per value, plus its two quotes. */
const VALUE_CHARS = 1024;
const TIME_LIMIT_MS = 120_000;
const MEMORY_FACTOR = 16;
/** An idle hop has at most one pending read and one pending write, each seen by us and possibly the carrier. */
const LISTENER_BOUND = 4;

const entry = new URL("../test/sdk.ts", import.meta.url);

if (typeof globalThis.gc !== "function") {
  console.error("retention: run with node --expose-gc");
  process.exit(2);
}
let lib;
try {
  const { initialize } = await import("../../../dist/index.js");
  await initialize();
  lib = await import(entry.href);
} catch (cause) {
  console.error(
    `retention: cannot load ${entry.href}: ${cause?.message ?? cause}`,
  );
  console.error(
    "build first (npm run build in packages/typescript), on a Node with type stripping",
  );
  process.exit(2);
}

/** Serving host configuration: the SDK has no default admission. */
const HOST = Object.freeze({ admit: lib.admitInterface });

// ---- bounds

const started = performance.now();
const rssLimit =
  process.memoryUsage.rss() +
  MEMORY_FACTOR * WINDOWS * ITEMS * (VALUE_CHARS + 2);
let current = "setup";
const results = [];

function stop(message, code) {
  console.error(`retention: ${message}`);
  for (const result of results)
    console.error(`  completed: ${result.name}, ${perItem(result.slope)}`);
  process.exit(code);
}

const watchdog = setInterval(() => {
  const rss = process.memoryUsage.rss();
  if (rss > rssLimit)
    stop(
      `memory bound hit during ${current}: rss ${mib(rss)} > ${mib(rssLimit)}`,
      1,
    );
  if (performance.now() - started > TIME_LIMIT_MS)
    stop(`time bound (${TIME_LIMIT_MS} ms) hit during ${current}`, 1);
}, 50);
process.on("unhandledRejection", (cause) =>
  stop(`unhandled rejection during ${current}: ${cause?.stack ?? cause}`, 1),
);

// ---- measurement

const mib = (bytes) => `${(bytes / 2 ** 20).toFixed(2)} MiB`;
const perItem = (bytes) => `${bytes >= 0 ? "+" : ""}${bytes.toFixed(1)} B/item`;

function sample() {
  const { heapUsed, rss, external, arrayBuffers } = process.memoryUsage();
  return { heapUsed, rss, external, arrayBuffers };
}

async function collect() {
  for (let i = 0; i < 3; i++) {
    await new Promise((resolve) => setImmediate(resolve));
    globalThis.gc();
  }
}

async function checkpoint() {
  const before = sample();
  await collect();
  return { before, after: sample() };
}

const abortListeners = (signal) =>
  signal === undefined ? -1 : getEventListeners(signal, "abort").length;

async function measure(scenario) {
  current = scenario.name;
  const base = await checkpoint();
  await scenario.start();
  const windows = [];
  for (let k = 0; k < WINDOWS; k++) {
    current = `${scenario.name}, window ${k + 1}`;
    await scenario.window(k);
    windows.push({ ...(await checkpoint()), listeners: scenario.listeners() });
  }
  current = `${scenario.name}, terminal`;
  const problem = await scenario.finish();
  const closed = { ...(await checkpoint()), listeners: scenario.listeners() };
  const first = windows[0];
  const last = windows[windows.length - 1];
  const span = (WINDOWS - 1) * ITEMS;
  const result = {
    name: scenario.name,
    base,
    windows,
    closed,
    problems: problem === undefined ? [] : [problem],
    slope: (last.after.heapUsed - first.after.heapUsed) / span,
    slopeBeforeGc: (last.before.heapUsed - first.before.heapUsed) / span,
    rssSlope: (last.after.rss - first.after.rss) / span,
    released: last.after.heapUsed - closed.after.heapUsed,
  };
  results.push(result);
  return result;
}

function listenerProblems(result) {
  const problems = [];
  const first = result.windows[0].listeners;
  result.windows.forEach((window, k) => {
    if (JSON.stringify(window.listeners) !== JSON.stringify(first)) {
      problems.push(
        `window ${k + 1} listeners ${JSON.stringify(window.listeners)} differ from window 1 ${JSON.stringify(first)}`,
      );
    }
  });
  for (const [where, n] of Object.entries(first)) {
    if (n < 0) problems.push(`${where}: signal never observed`);
    else if (n > LISTENER_BOUND)
      problems.push(`${where}: ${n} abort listeners on an idle exchange`);
  }
  for (const [where, n] of Object.entries(result.closed.listeners)) {
    if (n > 0)
      problems.push(`${where}: ${n} abort listeners after the terminal`);
  }
  return problems;
}

// ---- synthetic values, document and provider

const scratch = Buffer.alloc(VALUE_CHARS + 2);
let serial = 0;

/** A JSON string text no other value repeats, as a fresh flat heap string. */
function valueText() {
  const id = (serial++).toString(36).padStart(12, "0");
  scratch.fill(0x61 + (serial % 26), 1, VALUE_CHARS + 1);
  scratch[0] = 0x22;
  scratch[VALUE_CHARS + 1] = 0x22;
  scratch.write(id, 1, "latin1");
  return scratch.toString("latin1");
}

const KIND = "example.retention@1";
const MODES = ["stream", "sink", "echo"];
const DOCUMENT = JSON.stringify({
  openbindings: "0.2.0",
  name: "Retention control",
  operations: Object.fromEntries(MODES.map((mode) => [mode, {}])),
  sources: { s: { kind: KIND } },
  bindings: Object.fromEntries(
    MODES.map((mode) => [
      `${mode}.b`,
      { operation: mode, source: "s", data: mode },
    ]),
  ),
});
const VIEW = lib.admitInterface(DOCUMENT);
if (lib.isBoundaryFailure(VIEW))
  stop(`synthetic document refused: ${VIEW.kind}`, 2);

const openFrame = (operation) =>
  `{"kind":"open","input":{"interface":${DOCUMENT},"operation":"${operation}"}}`;

function invoke(invoker, operation) {
  const admission = invoker.invoke(
    {
      interface: VIEW,
      address: { kind: "operation", name: operation },
      context: undefined,
    },
    {},
  );
  if (admission.status !== "admitted")
    throw new Error(`refused: ${admission.failure.kind}`);
  return admission.value;
}

/** Releases items one window at a time, so every checkpoint runs while the exchange is open and idle. */
class Gate {
  limit = 0;
  closed = false;
  #wake;
  open(count) {
    this.limit += count;
    this.#notify();
  }
  close() {
    this.closed = true;
    this.#notify();
  }
  /** True once item `i` may be produced; false once the gate closed first. */
  async pass(i) {
    while (i >= this.limit) {
      if (this.closed) return false;
      await new Promise((resolve) => {
        this.#wake = resolve;
      });
    }
    return true;
  }
  #notify() {
    const wake = this.#wake;
    this.#wake = undefined;
    wake?.();
  }
}

class Counter {
  value = 0;
  #target = Infinity;
  #reached;
  bump() {
    if (++this.value < this.#target) return;
    const reached = this.#reached;
    this.#target = Infinity;
    this.#reached = undefined;
    reached?.();
  }
  until(target) {
    if (this.value >= target) return Promise.resolve();
    this.#target = target;
    return new Promise((resolve) => {
      this.#reached = resolve;
    });
  }
}

/** A hosted invoker: `sink` counts inputs, `stream` emits gated unique values, `echo` returns each input. */
function hostedInvoker(hooks = {}) {
  return new lib.DefaultOperationInvoker({
    canActOn: (kind) => kind === KIND,
    handlePreflight: async () => ({ kind: "answer", challenge: null }),
    handleInvoke: async (request, io) => {
      switch (request.binding) {
        case "sink.b":
          for (
            let value = await io.receive();
            value !== undefined;
            value = await io.receive()
          )
            hooks.received.bump();
          return lib.COMPLETE;
        case "stream.b":
          while (await hooks.gate.pass(hooks.produced)) {
            hooks.produced++;
            await io.send(lib.Json.of(valueText()));
          }
          return lib.COMPLETE;
        case "echo.b":
          for (
            let value = await io.receive();
            value !== undefined;
            value = await io.receive()
          )
            await io.send(value);
          return lib.COMPLETE;
        default:
          return lib.errorOutcome(lib.InvocationError.executionFailed());
      }
    },
  });
}

const kindOf = (frame) => frame?.event.kind;

// ---- scenarios

/** Delegate side, output direction: a carrier read per value. The carrier ignores its signal and abort(). */
function remoteOutputs() {
  const gate = new Gate();
  let exchange;
  let produced = 0;
  let call;
  const carrier = {
    write: async (_frame, signal) => {
      exchange = signal;
      return "accepted";
    },
    end: () => undefined,
    read: async (signal) => {
      exchange = signal;
      if (!(await gate.pass(produced))) return '{"kind":"complete"}';
      const binding = produced++ === 0 ? '"binding":"stream.b",' : "";
      return `{"kind":"output",${binding}"value":${valueText()}}`;
    },
    abort: () => undefined,
  };
  return {
    name: "remote: delegate reads outputs",
    start: async () => {
      call = invoke(
        new lib.RemoteOperationInvoker({ connect: () => carrier }),
        "stream",
      );
    },
    window: async () => {
      gate.open(ITEMS);
      for (let i = 0; i < ITEMS; i++) {
        if (kindOf(await call.output.next()) !== "output")
          throw new Error("expected an output");
      }
    },
    finish: async () => {
      gate.close();
      const last = kindOf(await call.output.next());
      if (last !== "complete" || (await call.output.next()) !== undefined)
        return `terminal ${last}, expected complete`;
      return undefined;
    },
    listeners: () => ({ exchange: abortListeners(exchange) }),
  };
}

/** Delegate side, input direction: a carrier write per value, with one output read pending throughout. */
function remoteInputs() {
  const written = new Counter();
  let exchange;
  let end;
  const ended = new Promise((resolve) => {
    end = resolve;
  });
  let call;
  let last;
  const carrier = {
    write: async (frame, signal) => {
      exchange = signal;
      if (frame.startsWith('{"kind":"input"')) written.bump();
      return "accepted";
    },
    end: () => undefined,
    read: (signal) => {
      exchange = signal;
      return ended;
    },
    abort: () => undefined,
  };
  return {
    name: "remote: delegate writes inputs",
    start: async () => {
      call = invoke(
        new lib.RemoteOperationInvoker({ connect: () => carrier }),
        "sink",
      );
      last = call.output.next();
    },
    window: async (k) => {
      for (let i = 0; i < ITEMS; i++) {
        if ((await call.input.send(lib.Json.of(valueText()))) !== "accepted")
          throw new Error("input refused");
      }
      await written.until((k + 1) * ITEMS);
    },
    finish: async () => {
      call.input.close();
      end('{"kind":"complete","binding":"sink.b"}');
      const terminal = kindOf(await last);
      if (terminal !== "complete" || (await call.output.next()) !== undefined)
        return `terminal ${terminal}, expected complete`;
      return undefined;
    },
    listeners: () => ({ exchange: abortListeners(exchange) }),
  };
}

/** A scripted server end whose signal never aborts, so the serving host bounds its own waits. */
function serverEnd(read, write) {
  const lifetime = new AbortController();
  return {
    end: { read, write, end: () => undefined, signal: lifetime.signal },
    signal: lifetime.signal,
  };
}

/** Serving side, input direction: a server-end read per value. */
function hostedInputs() {
  const gate = new Gate();
  const received = new Counter();
  let opened = false;
  let produced = 0;
  const written = [];
  const { end, signal } = serverEnd(
    async () => {
      if (!opened) {
        opened = true;
        return openFrame("sink");
      }
      if (!(await gate.pass(produced))) return lib.CLOSE_FRAME;
      produced++;
      return `{"kind":"input","value":${valueText()}}`;
    },
    async (frame) => {
      written.push(frame);
      return "accepted";
    },
  );
  let served;
  return {
    name: "hosted: serving host reads inputs",
    start: async () => {
      served = lib.serveOperationInvoker(
        hostedInvoker({ received }),
        end,
        HOST,
      );
    },
    window: async (k) => {
      gate.open(ITEMS);
      await received.until((k + 1) * ITEMS);
    },
    finish: async () => {
      gate.close();
      await served;
      return written.length === 1 && written[0].startsWith('{"kind":"complete"')
        ? undefined
        : `wrote ${written.join(" ")}`;
    },
    listeners: () => ({ hosted: abortListeners(signal) }),
  };
}

/** Serving side, output direction: a server-end write per value. Its second read never settles. */
function hostedOutputs() {
  const hooks = { gate: new Gate(), produced: 0 };
  const outputs = new Counter();
  let opened = false;
  let terminal;
  const { end, signal } = serverEnd(
    async () => {
      if (opened) return new Promise(() => undefined);
      opened = true;
      return openFrame("stream");
    },
    async (frame) => {
      if (frame.startsWith('{"kind":"output"')) outputs.bump();
      else terminal = frame;
      return "accepted";
    },
  );
  let served;
  return {
    name: "hosted: serving host writes outputs",
    start: async () => {
      served = lib.serveOperationInvoker(hostedInvoker(hooks), end, HOST);
    },
    window: async (k) => {
      hooks.gate.open(ITEMS);
      await outputs.until((k + 1) * ITEMS);
    },
    finish: async () => {
      hooks.gate.close();
      await served;
      return terminal === '{"kind":"complete"}'
        ? undefined
        : `terminal ${terminal}`;
    },
    listeners: () => ({ hosted: abortListeners(signal) }),
  };
}

/** Both sides, both directions: delegate > loopback > serving host, echoing each value. */
function loopbackEcho() {
  const tap = { exchange: undefined, hosted: undefined, served: undefined };
  const hop = lib.loopback((end) => {
    tap.hosted = end.signal;
    tap.served = lib.serveOperationInvoker(hostedInvoker(), end, HOST);
    return tap.served;
  });
  const connect = async (signal) => {
    const carrier = await hop.connect(signal);
    return {
      write: (frame, exchange) => {
        tap.exchange = exchange;
        return carrier.write(frame, exchange);
      },
      end: () => carrier.end(),
      read: (exchange) => {
        tap.exchange = exchange;
        return carrier.read(exchange);
      },
      abort: () => carrier.abort(),
    };
  };
  let call;
  return {
    name: "remote+hosted: echo over loopback",
    start: async () => {
      call = invoke(new lib.RemoteOperationInvoker({ connect }), "echo");
    },
    window: async () => {
      for (let i = 0; i < ITEMS; i++) {
        if ((await call.input.send(lib.Json.of(valueText()))) !== "accepted")
          throw new Error("input refused");
        if (kindOf(await call.output.next()) !== "output")
          throw new Error("expected an echo");
      }
    },
    finish: async () => {
      call.input.close();
      const last = kindOf(await call.output.next());
      await tap.served;
      if (last !== "complete" || (await call.output.next()) !== undefined)
        return `terminal ${last}, expected complete`;
      return undefined;
    },
    listeners: () => ({
      exchange: abortListeners(tap.exchange),
      hosted: abortListeners(tap.hosted),
    }),
  };
}

/** One Promise.race per item, against one pending promise (retains) or a fresh one (collectable). */
function raceControl(shared) {
  let pending = new Promise(() => undefined);
  return {
    name: shared
      ? "control: race against one pending promise"
      : "control: race against a fresh pending promise",
    start: async () => undefined,
    window: async () => {
      for (let i = 0; i < ITEMS; i++) {
        await Promise.race([
          Promise.resolve("accepted"),
          shared ? pending : new Promise(() => undefined),
        ]);
      }
    },
    finish: async () => {
      pending = undefined;
      return undefined;
    },
    listeners: () => ({}),
  };
}

// ---- run and report

function print(result, verdict) {
  console.log(`\n${result.name}`);
  console.log(
    `  start:    heap ${mib(result.base.after.heapUsed)} after GC, rss ${mib(result.base.after.rss)}`,
  );
  result.windows.forEach((window, k) => {
    console.log(
      `  window ${k + 1}: heap ${mib(window.before.heapUsed)} before GC, ${mib(window.after.heapUsed)} after; ` +
        `rss ${mib(window.after.rss)}; abort listeners ${JSON.stringify(window.listeners)}`,
    );
  });
  console.log(
    `  ended:    heap ${mib(result.closed.after.heapUsed)} after GC (${mib(result.released)} released by ending); ` +
      `abort listeners ${JSON.stringify(result.closed.listeners)}`,
  );
  console.log(
    `  retained growth, windows 1→${WINDOWS}: ${perItem(result.slope)} after GC (${perItem(result.slopeBeforeGc)} before), ` +
      `${mib(result.slope * (WINDOWS - 1) * ITEMS)} over ${(WINDOWS - 1) * ITEMS} items, ` +
      `${(result.slope / (VALUE_CHARS + 2)).toFixed(2)}× the value size; rss ${perItem(result.rssSlope)}`,
  );
  if (verdict !== undefined) console.log(`  verdict:  ${verdict}`);
  for (const problem of result.problems) console.log(`  FAIL      ${problem}`);
}

console.log(
  `retention control: node ${process.version}, ${WINDOWS} windows × ${ITEMS} unique ${VALUE_CHARS + 2}-byte values per scenario`,
);
console.log(`library: ${entry.href}`);

const negative = await measure(raceControl(false));
const positive = await measure(raceControl(true));
const noise = negative.slope;
const floor = positive.slope;
const resolvable = floor > 2 * Math.abs(noise);
const boundary = (noise + floor) / 2;
print(negative);
print(positive);
console.log(
  `\nboundary: ${perItem(boundary)}, the midpoint of the controls (${resolvable ? "resolvable" : "NOT resolvable: inconclusive"})`,
);

const verdicts = {};
let failed = false;
for (const make of [
  remoteOutputs,
  remoteInputs,
  hostedInputs,
  hostedOutputs,
  loopbackEcho,
]) {
  let result;
  try {
    result = await measure(make());
  } catch (cause) {
    failed = true;
    console.log(`\n${current}\n  FAIL      ${cause?.stack ?? cause}`);
    continue;
  }
  result.problems.push(...listenerProblems(result));
  const verdict = !resolvable
    ? "inconclusive"
    : result.slope >= boundary
      ? "retained"
      : "not retained";
  verdicts[result.name] = {
    verdict,
    bytesPerItem: Math.round(result.slope),
    problems: result.problems.length,
  };
  if (verdict === "retained" || result.problems.length > 0) failed = true;
  print(result, verdict);
}

clearInterval(watchdog);
console.log(
  `\nRESULT ${JSON.stringify({ items: ITEMS, windows: WINDOWS, boundary: Math.round(boundary), noise: Math.round(noise), floor: Math.round(floor), verdicts })}`,
);
console.log(`elapsed ${((performance.now() - started) / 1000).toFixed(1)} s`);
process.exitCode = failed ? 1 : resolvable ? 0 : 2;
