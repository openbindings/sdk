// The README example for a caller that cancels and can still read the answer.
//
// Needs dist (npm run build). The lines between the example markers are the README
// block, byte for byte. The view and the kind are synthetic, and no process is stopped.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  COMPLETE,
  DefaultOperationInvoker,
} from "@openbindings/sdk/invocation";

// example:start
import { initialize } from "@openbindings/sdk";
import { serveOperationInvoker } from "@openbindings/sdk/invocation";

await initialize();

/** Serve one exchange. Abort `stop` when the caller cancels and can still read the answer. */
export function serveUntilStopped(invoker, end, options, stop) {
  const stoppable = {
    invoke: (request, call) =>
      invoker.invoke(request, {
        ...call,
        signal: AbortSignal.any([call.signal, stop]),
      }),
    preflight: (request, call) => invoker.preflight(request, call),
  };
  return serveOperationInvoker(stoppable, end, options);
}
// example:end

test("the README example is this file's tested example, byte for byte", () => {
  const lines = readFileSync(new URL(import.meta.url), "utf8").split("\n");
  const start = lines.indexOf("// example:start");
  const end = lines.indexOf("// example:end");
  assert.ok(start >= 0 && end > start, "example markers");
  const block = "```js\n" + lines.slice(start + 1, end).join("\n") + "\n```\n";
  const readme = readFileSync(new URL("../README.md", import.meta.url), "utf8");
  assert.ok(readme.includes(block), "README.md carries the tested example");
});

const never = new Promise(() => {});
const OPEN = '{"kind":"open","input":{"interface":{},"operation":"run"}}';
const VALUE = '{"kind":"input","value":1}';

/** Routing for one operation with one binding. Not a conformance check. */
function admit(text) {
  const record = {
    key: "run.b",
    operation: "run",
    source: "s",
    kind: "example.stop@1",
    data: undefined,
  };
  return {
    text,
    operationIdentifiedBy: (name) => (name === "run" ? name : undefined),
    binding: (key) => (key === record.key ? record : undefined),
    operationBindings: () => [record],
  };
}

/**
 * Serve `frames` from a caller that then sends nothing more, and stop once the server
 * has `read` that many frames and is busy with the last, or has `written` that many.
 */
async function serve(handleInvoke, frames, at) {
  const stop = new AbortController();
  const gone = new AbortController();
  const written = [];
  let read = 0;
  let readAtStop;
  const cancel = () => {
    readAtStop ??= read;
    stop.abort();
  };
  const end = {
    read: async () => {
      if (read === frames.length) return never;
      if (++read === at.read) setTimeout(cancel);
      return frames[read - 1];
    },
    write: async (frame) => {
      if (written.push(frame) === at.written) cancel();
      return "accepted";
    },
    end() {},
    signal: gone.signal,
  };
  const invoker = new DefaultOperationInvoker({
    canActOn: () => true,
    handlePreflight: async () => ({ kind: "answer", challenge: null }),
    handleInvoke,
  });
  await serveUntilStopped(invoker, end, { admit }, stop.signal);
  assert.ok(stop.signal.aborted, "the stop came");
  return { written, readAtStop };
}

const echo = async (_request, io) => {
  for (let value; (value = await io.receive()) !== undefined; )
    await io.send(value);
  return COMPLETE;
};

test("a stop while the binding waits for input is answered ERR_CANCELLED", async () => {
  const { written } = await serve(echo, [OPEN, VALUE], { written: 1 });
  assert.deepEqual(written, [
    '{"kind":"output","binding":"run.b","value":1}',
    '{"kind":"error","error":{"code":"ERR_CANCELLED"}}',
  ]);
});

test("a stop while the server is delivering an input is answered ERR_CANCELLED", async () => {
  // The provider takes nothing: one value fits its queue, and the second one waits.
  const frames = [OPEN, VALUE, VALUE, VALUE];
  const { written, readAtStop } = await serve(() => never, frames, { read: 3 });
  assert.equal(readAtStop, 3, "the second value was still waiting");
  assert.deepEqual(written, [
    '{"kind":"error","binding":"run.b","error":{"code":"ERR_CANCELLED"}}',
  ]);
});

test("a stop after the call completed changes nothing", async () => {
  const { written } = await serve(async () => COMPLETE, [OPEN], { written: 1 });
  assert.deepEqual(written, ['{"kind":"complete","binding":"run.b"}']);
});

test("first refusal survives later input failures at the serving host", async () => {
  const deep = "[".repeat(10001);
  for (const [text, code] of [
    [
      '{"kind":"input","k\\u0069nd":"input","value":' + deep,
      "ERR_FRAME_PROTOCOL",
    ],
    ['{"kind":"input","value":' + deep + "\ud800", "ERR_EXECUTION_FAILED"],
  ]) {
    const written = [];
    await serveOperationInvoker(
      {},
      {
        read: async () => text,
        write: async (frame) => {
          written.push(frame);
          return "accepted";
        },
        signal: new AbortController().signal,
        end() {},
      },
      { admit },
    );
    assert.deepEqual(
      written.map((f) => JSON.parse(f).error.code),
      [code],
    );
  }
});
