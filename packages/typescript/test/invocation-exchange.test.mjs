// The project's message exchange cases against both sides of a delegated call:
// `serveOperationInvoker` answers the `service` cases, and `RemoteOperationInvoker` reads
// the answers of the `caller` cases. The cases and what they expect come from the interfaces
// repository (conformance/README.md there, "Message exchange"). Only the carriers and the
// illustrative kind below are ours.
//
// The view is synthetic. Invocation JSON still needs the SDK's Wasm engine.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { initialize } from "../dist/index.js";
import {
  COMPLETE,
  ContextChallenge,
  DefaultOperationInvoker,
  InvocationError,
  Json,
  RemoteOperationInvoker,
  errorOutcome,
  isBoundaryFailure,
  serveOperationInvoker,
  servePreflight,
} from "../dist/invocation.js";
import { admitInterface } from "./invocation/test/routing.ts";

await initialize();

const folder = new URL(
  "../../../crates/openbindings-invocation/tests/fixtures/conformance/exchange/",
  import.meta.url,
);
const files = readdirSync(folder)
  .filter((name) => name !== "fixture.schema.json")
  .sort()
  .map((name) => JSON.parse(readFileSync(new URL(name, folder), "utf8")));
const KIND = "example.exchange@1";
const CHALLENGE = files.find((file) => file.cluster === "context").tests[0]
  .expected.terminal.error.data;

const settled = (ms = 10) => new Promise((resolve) => setTimeout(resolve, ms));
const json = (value) => {
  const exact = Json.of(JSON.stringify(value));
  assert.ok(!isBoundaryFailure(exact));
  return exact;
};
const failed = (code, data) =>
  errorOutcome(
    InvocationError.fromText(
      JSON.stringify(data === undefined ? { code } : { code, data }),
    ),
  );

/** The illustrative kind of the cases. `gate` opens at a case's `release` step. */
class ExchangeKind {
  ran = 0;
  gate = Promise.withResolvers();
  canActOn(kind) {
    return kind === KIND;
  }
  #mode({ interface: view, binding }) {
    return JSON.parse(view.binding(binding).data.text);
  }
  #granted({ context }) {
    return (
      context !== undefined &&
      JSON.parse(context.value.text).accessToken === "granted"
    );
  }
  async handlePreflight(request) {
    const challenge =
      this.#mode(request) === "guarded" && !this.#granted(request)
        ? ContextChallenge.parse(json(CHALLENGE))
        : null;
    return { kind: "answer", challenge };
  }
  async handleInvoke(request, io) {
    this.ran++;
    let mode = this.#mode(request);
    if (mode === "guarded") {
      if (!this.#granted(request)) return failed("CONTEXT_REQUIRED", CHALLENGE);
      mode = "echo";
    }
    let taken = 0;
    switch (mode) {
      case "echo":
        for (let value; (value = await io.receive()) !== undefined; )
          await io.send(value);
        return COMPLETE;
      case "count":
        while ((await io.receive()) !== undefined) taken++;
        await io.send(json(taken));
        return COMPLETE;
      case "done":
        return COMPLETE;
      case "pause":
        await this.gate.promise;
        return COMPLETE;
      case "announce":
        io.closeInput();
        await io.send(json("ready"));
        return COMPLETE;
      case "take-one": {
        const value = await io.receive();
        io.closeInput();
        await io.send(value);
        await this.gate.promise;
        return COMPLETE;
      }
      case "fail-after-one":
        await io.send(json(1));
        return failed("example.exchange.failed", null);
      case "fail-without-data":
        return failed("example.exchange.failed");
      case "refuse":
        return failed("ERR_REFUSED", { reason: "quota" });
    }
    throw new Error(`unknown mode ${mode}`);
  }
}

/** One frame as the case compares it: an output keeps the exact text of its value. */
function readFrame(text) {
  const { value: _value, ...frame } = JSON.parse(text);
  if (frame.kind === "output")
    frame.text = /"value":(.*)\}$/s.exec(text)[1].trim();
  return frame;
}

function compare(expected, outputs, terminal) {
  const wanted =
    expected.outputsText ?? expected.outputs.map((v) => JSON.stringify(v));
  // `mayFail` also permits an error. This SDK keeps every number, so it is held to the values.
  assert.deepEqual(outputs, wanted, "outputs, in order");
  assert.equal(terminal.kind, expected.terminal.kind, "the final outcome");
  const { error } = expected.terminal;
  if (error === undefined) return;
  assert.equal(terminal.error.code, error.code);
  if ("data" in error) assert.deepEqual(terminal.error.data, error.data);
  if (error.withoutData) assert.equal("data" in terminal.error, false);
}

/** Send the steps of a `service` case to the serving side, and read what it answers. */
async function runService(document, { steps, expected }, inputCapacity) {
  const kind = new ExchangeKind();
  const messages = [];
  const waiting = [];
  const push = (message) => {
    const reader = waiting.shift();
    if (reader) message().then(reader.resolve, reader.reject);
    else messages.push(message);
  };
  const say = (text) => push(async () => text);
  const answers = [];
  let ended = false;
  const cancel = new AbortController();
  const local = new DefaultOperationInvoker(kind);
  const invoker = {
    invoke: (request, options) =>
      local.invoke(request, {
        ...options,
        signal: AbortSignal.any([options.signal, cancel.signal]),
      }),
    preflight: (request, options) => local.preflight(request, options),
  };
  const end = {
    signal: new AbortController().signal,
    read() {
      const message = messages.shift();
      if (message) return message();
      const reader = Promise.withResolvers();
      waiting.push(reader);
      return reader.promise;
    },
    write: async (text) => {
      answers.push(readFrame(text));
      return "accepted";
    },
    end: () => {
      ended = true;
    },
  };
  const serving = serveOperationInvoker(invoker, end, {
    admit: admitInterface,
    limits: { inputCapacity },
  });
  for (const step of steps) {
    if (step.open)
      say(
        JSON.stringify({
          kind: "open",
          input: { interface: document, ...step.open },
        }),
      );
    else if (step.send) say(JSON.stringify(step.send));
    else if (step.sendText) say(step.sendText);
    else if (step.await)
      while (!answers.some((frame) => frame.kind === step.await))
        await settled(1);
    else if (step.release) {
      // Every message already sent arrives first.
      await settled();
      kind.gate.resolve();
    } else if (step.cancel) cancel.abort();
    else if (step.end === "finished") say('{"kind":"close"}');
    // The end of a pipe: nothing in it tells a caller that finished from one that is gone.
    else if (step.end === "unmarked") say(undefined);
    else if (step.end === "lost")
      push(() => Promise.reject(new Error("connection reset")));
    else assert.fail(`unknown step ${JSON.stringify(step)}`);
  }
  await serving;
  assert.ok(ended, "the exchange was released");
  const terminal = answers.pop();
  const outputs = answers.filter((frame) => frame.kind !== "input_closed");
  assert.ok(
    outputs.every((frame) => frame.kind === "output"),
    "one final outcome, at the end",
  );
  compare(
    expected,
    outputs.map((frame) => frame.text),
    terminal,
  );
  const binding =
    expected.binding === undefined ? steps[0].open.binding : expected.binding;
  assert.deepEqual(
    [...answers, terminal].map((frame) => frame.binding ?? null),
    [...answers, terminal].map((_, i) => (i === 0 ? binding : null)),
    "the first answer alone names the binding",
  );
}

/** Play the service of a `caller` case to the delegating side, and read what its caller gets. */
async function runCaller(document, { steps, expected }) {
  const [binding] = Object.keys(document.bindings);
  const script = steps.map((step, i) => {
    if (step.end === "orderly") return async () => undefined;
    if (step.end === "lost")
      return () => Promise.reject(new Error("connection reset"));
    const frame = step.answer;
    // For an operation invoker, the harness names the binding in the first answer.
    const text =
      step.answerText ??
      JSON.stringify(i === 0 ? { ...frame, binding } : frame);
    return async () => text;
  });
  let connections = 0;
  const invoker = new RemoteOperationInvoker({
    connect: () => {
      connections++;
      return {
        write: async () => "accepted",
        end() {},
        read: () => script.shift()(),
        abort() {},
      };
    },
  });
  const admission = invoker.invoke({
    interface: admitInterface(JSON.stringify(document)),
    address: { kind: "binding", binding },
    context: undefined,
  });
  assert.equal(admission.status, "admitted");
  const call = admission.value;
  call.input.close();
  const outputs = [];
  let terminal;
  for await (const event of call.output) {
    if (event.kind === "output") outputs.push(event.value.text);
    else if (event.kind === "error")
      terminal = { kind: "error", error: JSON.parse(event.error.toText()) };
    else if (event.kind === "complete") terminal = event;
  }
  compare(expected, outputs, terminal);
  assert.equal(connections, 1, "nothing is sent again");
}

async function runPreflight(document, { steps, expected }) {
  const kind = new ExchangeKind();
  const ask = servePreflight(new DefaultOperationInvoker(kind), {
    admit: admitInterface,
  });
  const answer = await ask(
    JSON.stringify({ interface: document, ...steps[0].preflight }),
    new AbortController().signal,
  );
  assert.equal(answer.kind, "result");
  const { binding, challenge } = JSON.parse(answer.text);
  assert.equal(binding, expected.binding);
  assert.deepEqual(challenge, expected.challenge);
  assert.equal(kind.ran, 0, "the operation was not run");
}

let ran = 0;
for (const { cluster, document, tests } of files)
  for (const fixture of tests) {
    const name = `${cluster}: ${fixture.description}`;
    ran++;
    if (fixture.steps[0].preflight)
      test(name, () => runPreflight(document, fixture));
    else if (fixture.role === "caller")
      test(name, () => runCaller(document, fixture));
    // With room for one value the others wait at the carrier, with more they wait in the SDK.
    else
      test(name, async () => {
        for (const capacity of [1, 8])
          await runService(document, fixture, capacity);
      });
  }

test("every published case ran", () => {
  assert.equal(files.length, 14);
  assert.equal(ran, 49);
});

test("a connector cannot suppress settlement of a pending input write", async () => {
  await pendingWrite(false);
});

test("freezing a live diagnostic cannot suppress release or change the final counts", async () => {
  await pendingWrite(true);
});

test("removing the caller listener observes the same final counts as the terminal", async () => {
  await pendingWrite(false, true);
});

async function pendingWrite(freezeDiagnostic, observeRemoval = false) {
  let started, accept;
  const writing = new Promise((resolve) => {
    started = resolve;
  });
  const pending = new Promise((resolve) => {
    accept = resolve;
  });
  let releases = 0,
    exchange;
  const invoker = new RemoteOperationInvoker({
    connect(signal) {
      signal.addEventListener("abort", (event) =>
        event.stopImmediatePropagation(),
      );
      return {
        async write(frame, local) {
          if (JSON.parse(frame).kind === "input") {
            exchange = local;
            started();
            await pending;
          }
          return "accepted";
        },
        read: () => new Promise(() => {}),
        end() {},
        abort() {
          releases++;
        },
      };
    },
  });
  const document = {
    openbindings: "0.2.0",
    operations: { work: {} },
    sources: { api: { kind: KIND } },
    bindings: { run: { operation: "work", source: "api" } },
  };
  const owner = new AbortController();
  const snapshots = [];
  if (observeRemoval) {
    const remove = owner.signal.removeEventListener.bind(owner.signal);
    owner.signal.removeEventListener = (...args) => {
      remove(...args);
      snapshots.push([
        call.control.outcome()?.error?.code,
        evidence.written,
        evidence.unwritten,
      ]);
    };
  }
  const admission = invoker.invoke(
    {
      interface: admitInterface(JSON.stringify(document)),
      address: { kind: "binding", binding: "run" },
    },
    observeRemoval ? { signal: owner.signal } : undefined,
  );
  assert.equal(admission.status, "admitted");
  const call = admission.value;
  await call.input.send(Json.parse("17"));
  const next = call.output.next();
  await writing;
  const evidence = call.control.diagnostic();
  if (freezeDiagnostic) Object.freeze(evidence);
  call.control.cancel();
  assert.equal((await next).event.error.code, "ERR_CANCELLED");
  assert.equal(exchange.aborted, true);
  assert.equal(releases, 1);
  assert.ok(Object.isFrozen(evidence));
  assert.equal(evidence.written, 0);
  assert.equal(evidence.unwritten, 1);
  if (observeRemoval) assert.deepEqual(snapshots, [["ERR_CANCELLED", 0, 1]]);
  accept();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(releases, 1);
  assert.equal(evidence.written, 0);
  assert.equal(evidence.unwritten, 1);
}

test("serve never answers a late frame after the connection has gone", async () => {
  const owner = new AbortController();
  owner.signal.addEventListener("abort", (event) =>
    event.stopImmediatePropagation(),
  );
  let ends = 0,
    writes = 0,
    deliver;
  const pending = new Promise((resolve) => {
    deliver = resolve;
  });
  const serving = serveOperationInvoker(
    { invoke: () => assert.fail("not admitted") },
    {
      signal: owner.signal,
      read: () => pending,
      async write() {
        writes++;
        return "accepted";
      },
      end() {
        ends++;
      },
    },
    { admit: () => assert.fail("not an open frame") },
  );
  owner.abort();
  deliver('{"kind":"close"}');
  await serving;
  assert.equal(writes, 0);
  assert.equal(ends, 1);
});

test("carrier EOF and rejection with undefined retain distinct local evidence", async () => {
  const document = {
    openbindings: "0.2.0",
    operations: { work: {} },
    sources: { api: { kind: KIND } },
    bindings: { run: { operation: "work", source: "api" } },
  };
  for (const rejected of [false, true]) {
    let releases = 0;
    const invoker = new RemoteOperationInvoker({
      connect: () => ({
        write: async () => "accepted",
        read: () =>
          rejected ? Promise.reject(undefined) : Promise.resolve(undefined),
        end() {},
        abort() {
          releases++;
        },
      }),
    });
    const admission = invoker.invoke({
      interface: admitInterface(JSON.stringify(document)),
      address: { kind: "binding", binding: "run" },
    });
    assert.equal(admission.status, "admitted");
    const call = admission.value;
    const terminal = await call.output.next();
    assert.equal(terminal.event.error.code, "ERR_TRANSPORT_CLOSED");
    const evidence = call.control.diagnostic();
    assert.deepEqual(evidence, {
      kind: "remote-input-evidence",
      written: 0,
      unwritten: 0,
    });
    assert.equal(evidence.cause, undefined);
    assert.equal(evidence.hasCause, rejected);
    assert.equal(releases, 1);
  }
});
