/** Lifecycle, carrier and frame cases that need a specific lane or a scripted peer. */
import {
  admitInterface,
  checkJson,
  CLOSE_FRAME,
  COMPLETE,
  Context,
  ContextChallenge,
  decodeInputFrame,
  decodeOpenInput,
  decodeOutputFrame,
  decodePreflightResult,
  DefaultOperationInvoker,
  errorOutcome,
  Invocation,
  invocationLimits,
  invokeBinding,
  InvocationError,
  isBoundaryFailure,
  isScanFailure,
  Json,
  loopback,
  MAX_DEPTH,
  objectMembers,
  preflightBinding,
  RemoteOperationInvoker,
  serveOperationInvoker,
  servePreflight,
  unlessAborted,
  unresolved,
  utf8Length,
  type Admission,
  type BindingInvoker,
  type BindingRequest,
  type CanActOnKind,
  type Connect,
  type FrameServerEnd,
  type InterfaceView,
  type InvocationLimits,
  type InvokeOptions,
  type OperationAddress,
  type OperationInvoker,
  type OperationRequest,
  type Outcome,
  type PreflightAnswer,
  type PreflightCarrier,
  type RemoteInputEvidence,
  type ScanFailure,
} from "./sdk.ts";
import {
  CHALLENGE_TEXT,
  DOCUMENT_TEXT,
  GRANTED_CONTEXT,
  KIND,
} from "./data.ts";
import { delegateFixture } from "./delegate-fixture.ts";
import { FixtureKind } from "./fixture-kind.ts";
import { assert, equal, rejects, test, tick, ticks } from "./harness.ts";
import {
  bind,
  describe,
  HOST,
  invoke,
  op,
  range,
  request,
  transcript,
  VIEW,
} from "./lanes.ts";

const local = (
  limits?: Partial<InvocationLimits>,
): { kind: FixtureKind; invoker: DefaultOperationInvoker } => {
  const kind = new FixtureKind();
  return { kind, invoker: new DefaultOperationInvoker(kind, limits) };
};

const codeOf = (call: Invocation): string | undefined => {
  const outcome = call.control.outcome();
  return outcome?.kind === "error" ? outcome.error.code : outcome?.kind;
};

// ---- exact JSON

test("scanner keeps exact spellings and refuses malformed text", () => {
  equal(
    checkJson('[9007199254740993,-0,1.5e-7,"\\u00e9"]', "none"),
    undefined,
    "valid",
  );
  for (const bad of ["01", "[1,]", '{"a"}', "nul", '"\\x"', "1 2", ""]) {
    assert(checkJson(bad, "none") !== undefined, `refuses ${bad}`);
  }
  const members = objectMembers('{"v": 9007199254740993 ,"s":"x"}');
  assert(!("reason" in members), "object members");
  equal(members.get("v"), "9007199254740993", "raw number slice");
});

test("scanner duplicate policy and unpaired surrogates", () => {
  equal(
    checkJson('{"a":1,"a":2}', "top")?.reason,
    "duplicate-member",
    "top duplicate",
  );
  equal(
    checkJson('{"a":1,"a":2}', "none"),
    undefined,
    "opaque value may repeat",
  );
  equal(
    checkJson('{"o":{"a":1,"a":2}}', "top"),
    undefined,
    "nested allowed under top",
  );
  equal(
    checkJson('{"o":{"a":1,"a":2}}', "all")?.reason,
    "duplicate-member",
    "nested refused under all",
  );
  equal(
    checkJson('{"\\u0061":1,"a":2}', "top")?.reason,
    "duplicate-member",
    "decoded names compare",
  );
  equal(
    checkJson('"\uD800"', "none")?.reason,
    "unpaired-surrogate",
    "literal lone surrogate",
  );
  equal(
    checkJson('"\\ud800"', "none"),
    undefined,
    "escaped lone surrogate is exact JSON",
  );
  // Corrected bound: the SDK's 10,000 levels, not the earlier 512.
  equal(
    checkJson("[".repeat(10_001) + "]".repeat(10_001), "none")?.reason,
    "depth-limit",
    "depth",
  );
});

// ---- portable errors and context

test("error admission and diagnostic visibility are distinct", () => {
  const data = Json.of('{"message":"private-note","schema":{}}');
  assert(isBoundaryFailure(InvocationError.create("", data)), "empty code");
  for (const code of [
    "CONTEXT_REQUIRED",
    "ERR_REFUSED",
    "ERR_CANCELLED",
    "ERR_EXECUTION_FAILED",
    "ERR_TRANSPORT_CLOSED",
    "ERR_FRAME_PROTOCOL",
    "ERR_OPERATION_NOT_FOUND",
    "ERR_BINDING_NOT_FOUND",
    "ERR_BINDING_SELECTION_REQUIRED",
  ]) {
    const payload =
      code === "ERR_BINDING_SELECTION_REQUIRED"
        ? Json.of('{"candidates":["private-note","other"]}')
        : data;
    const error = InvocationError.of(code, payload);
    equal(
      error.contextRequired() !== undefined,
      code === "CONTEXT_REQUIRED",
      code,
    );
    equal(error.data?.text, payload.text, code);
    equal(String(error), "InvocationError(" + code + ")", code);
  }
  for (const code of [
    "context_required",
    "CONTEXT_REQUIRED ",
    "ERR_REFUSED!",
    "__proto__",
  ]) {
    const error = InvocationError.of(code, Json.of("null"));
    equal(error.code, code, "exact code");
    equal(error.data?.text, "null", code);
    equal(error.contextRequired(), undefined, code);
    equal(String(error), "InvocationError(<redacted>)", code);
  }
  const escaped = '{"code":"CONTEX\\u0054_REQUIRED","data":null}';
  assert(isBoundaryFailure(InvocationError.fromText(escaped)), "escaped code");
});

test("errors preserve absent versus null data and redact application codes", () => {
  equal(InvocationError.refused().toText(), '{"code":"ERR_REFUSED"}', "absent");
  equal(
    InvocationError.refused(Json.of("null")).toText(),
    '{"code":"ERR_REFUSED","data":null}',
    "null",
  );
  equal(
    String(InvocationError.of("app.secret", Json.string("s3cret"))),
    "InvocationError(<redacted>)",
    "redacted",
  );
  equal(
    String(InvocationError.cancelled()),
    "InvocationError(ERR_CANCELLED)",
    "governed code shown",
  );
  assert(
    isBoundaryFailure(InvocationError.create("CONTEXT_REQUIRED")),
    "challenge data required",
  );
  assert(
    isBoundaryFailure(
      InvocationError.create(
        "CONTEXT_REQUIRED",
        Json.of('{"message":"","schema":{}}'),
      ),
    ),
    "nonempty message",
  );
  assert(isBoundaryFailure(InvocationError.create("\uD800")), "unpaired code");
  assert(
    isBoundaryFailure(InvocationError.fromText('{"code":"x","extra":1}')),
    "closed object",
  );
  assert(
    isBoundaryFailure(InvocationError.fromText('{"code":"x","code":"y"}')),
    "no duplicate collapse",
  );
  const context = Context.parse(Json.of(GRANTED_CONTEXT));
  equal(String(context), "Context(<redacted>)", "context never printed");
  assert(
    isBoundaryFailure(Context.parse(Json.of('{"a":{"b":1,"b":2}}'))),
    "context duplicates refused anywhere",
  );
});

// ---- admission

test("only absent or undefined limits use defaults", () => {
  const { kind, invoker } = local();
  const binding = { interface: VIEW, binding: "echo.b", context: undefined };
  for (const key of [
    "inputCapacity",
    "outputCapacity",
    "maxErrorBytes",
    "maxValueBytes",
  ]) {
    const missing = { [key]: undefined };
    assert(!isBoundaryFailure(invocationLimits(missing)), key);
    const limits = { [key]: null } as unknown as Partial<InvocationLimits>;
    assert(isBoundaryFailure(invocationLimits(limits)), key);
    const options = { limits };
    equal(invokeBinding(kind, binding, options).status, "refused", key);
    equal(preflightBinding(kind, binding, options).status, "refused", key);
    equal(invoker.invoke(request(op("echo")), options).status, "refused", key);
    equal(
      invoker.preflight(request(op("echo")), options).status,
      "refused",
      key,
    );
  }
  equal(kind.calls, 0, "no provider work");
});

test("invalid limits and malformed addresses are local refusals", () => {
  assert(
    isBoundaryFailure(invocationLimits({ inputCapacity: 0 })),
    "input capacity",
  );
  assert(
    isBoundaryFailure(invocationLimits({ maxErrorBytes: 255 })),
    "error budget",
  );
  assert(
    isBoundaryFailure(invocationLimits({ maxValueBytes: -1 })),
    "value policy",
  );
  const { kind, invoker } = local();
  equal(
    invoker.invoke(request(op("echo")), { limits: { outputCapacity: 0 } })
      .status,
    "refused",
    "operation limits",
  );
  equal(
    invokeBinding(kind, { interface: VIEW, binding: "", context: undefined })
      .status,
    "refused",
    "empty binding key",
  );
  equal(
    invoker.invoke(request(op("pair", [""]))).status,
    "refused",
    "empty selection key",
  );
  equal(kind.calls, 0, "no provider work");
});

// ---- driving and bounds

test("an unread invocation starts no provider work and input stays bounded", async () => {
  const { kind, invoker } = local();
  const call = invoke(invoker, request(op("echo")));
  equal(await call.input.send(Json.of("1")), "accepted", "fits the queue");
  let second = false;
  void call.input.send(Json.of("2")).then(() => {
    second = true;
  });
  await ticks(3);
  equal(kind.calls, 0, "lazy");
  equal(second, false, "second send waits for capacity");
  call.control.cancel();
  await tick();
  equal(second, true, "cancellation releases the pending send");
  equal(
    call.control.undeliveredInputs(),
    1,
    "the accepted value was never delivered",
  );
});

test("output backpressure bounds provider progress to output reads", async () => {
  const { kind, invoker } = local();
  const call = invoke(invoker, request(op("flood")));
  equal((await call.output.next())?.event.kind, "output", "first output");
  await ticks(5);
  assert(
    kind.effects <= 5,
    `committed ${kind.effects} outputs with capacity 4 and one read`,
  );
  call.output.abandon();
});

test("one read grants bounded credits and yields to the host between them", async () => {
  const { invoker } = local({ inputCapacity: 1000 });
  const call = invoke(invoker, request(op("count")));
  for (const value of range(1000))
    equal(await call.input.send(Json.of(value)), "accepted", "accepted");
  call.input.close();
  let fired = false;
  setTimeout(() => {
    fired = true;
  }, 0);
  const frame = await call.output.next();
  equal(
    frame === undefined ? undefined : describe(frame.event),
    "output:1000",
    "all inputs counted",
  );
  assert(fired, "the host timer ran before 1000 deliveries completed");
});

test("aborting a pending send submits nothing", async () => {
  const { invoker } = local();
  const call = invoke(invoker, request(op("echo")));
  equal(await call.input.send(Json.of("1")), "accepted", "first");
  const abort = new AbortController();
  const pending = call.input.send(Json.of("2"), { signal: abort.signal });
  await tick();
  abort.abort(new Error("withdraw"));
  await rejects(pending, "aborted send rejects");
  call.input.close();
  equal(
    await transcript(call, [], false),
    ["binding:echo.b", "output:1", "complete"],
    "only the accepted value",
  );
  equal(call.control.undeliveredInputs(), 0, "all accepted values delivered");
});

test("concurrent output reads are refused", async () => {
  const { invoker } = local();
  const call = invoke(invoker, request(op("park")));
  const first = call.output.next();
  const error = await rejects(call.output.next(), "second read rejects");
  equal((error as { code?: string }).code, "concurrent-read", "code");
  call.control.cancel();
  equal((await first)?.event.kind, "error", "first read observes cancellation");
});

test("value policy refuses large input locally and large output terminally", async () => {
  const { invoker } = local({ maxValueBytes: 1 });
  const echo = invoke(invoker, request(op("echo")));
  equal(await echo.input.send(Json.of("123")), "too-large", "refused locally");
  equal(echo.input.isClosed, false, "a size refusal does not close input");
  equal(
    await transcript(echo, ["7"]),
    ["binding:echo.b", "output:7", "complete"],
    "small value delivered",
  );
  const big = invoke(invoker, request(op("null")));
  equal(
    await transcript(big),
    ["binding:null.b", "error:ERR_EXECUTION_FAILED"],
    "oversized output",
  );
  equal(
    big.control.boundaryFailure(),
    { kind: "output-resource-limit", pointer: "/output" },
    "local evidence",
  );
});

test("terminal budget, reserved codes and exceptions become value-free failures", async () => {
  const { invoker } = local({ maxErrorBytes: 256 });
  const cases: [string, string, string][] = [
    ["big-error", "terminal-resource-limit", "/error"],
    ["reserved", "reserved-provider-code", "/error/code"],
    ["throw", "provider-exception", ""],
  ];
  for (const [mode, kind, pointer] of cases) {
    const call = invoke(invoker, request(op(mode)));
    equal(
      await transcript(call),
      [`binding:${mode}.b`, "error:ERR_EXECUTION_FAILED"],
      mode,
    );
    equal(
      call.control.boundaryFailure(),
      { kind, pointer },
      `${mode} evidence`,
    );
  }
  const thrown = invoke(invoker, request(op("throw")));
  await transcript(thrown);
  assert(
    thrown.control.diagnostic() instanceof Error,
    "the exception stays a local diagnostic",
  );
});

test("cancellation keeps committed output ahead of ERR_CANCELLED and releases work", async () => {
  const { kind, invoker } = local();
  const call = invoke(invoker, request(op("server")));
  equal(
    (await call.output.next())?.event.kind,
    "input-closed",
    "closure first",
  );
  equal((await call.output.next())?.event.kind, "output", "one output");
  call.control.cancel();
  call.control.cancel();
  const rest = await transcript(call, [], false);
  equal(rest[rest.length - 1], "error:ERR_CANCELLED", "cancel terminal last");
  equal(
    rest.slice(0, -1),
    rest.slice(0, -1).map((_, i) => `output:${i + 1}`),
    "committed prefix in order",
  );
  assert(rest.length - 1 <= 4, "at most the output capacity was committed");
  await ticks(3);
  equal(kind.live, 0, "provider released");
});

test("cancel after completion does not change the outcome", async () => {
  const { invoker } = local();
  const call = invoke(invoker, request(op("null")));
  equal(
    call.control.undeliveredInputs(),
    undefined,
    "unsettled count is unknown",
  );
  await transcript(call);
  call.control.cancel();
  equal(codeOf(call), "complete", "kept");
});

test("third-party construction: terminal suppresses an undelivered closure notice", async () => {
  const limits = invocationLimits();
  assert(!isBoundaryFailure(limits), "limits");
  const call = Invocation.create(
    limits,
    undefined,
    async (io, _signal, scope) => {
      if (scope.selectBinding(""))
        throw new Error("an empty key must be refused");
      await io.send(Json.of("1"));
      // Runs after the caller's read returned, so the notice is still unread at settlement.
      io.closeInput();
      return COMPLETE;
    },
  );
  const first = await call.output.next();
  equal(
    first === undefined ? undefined : describe(first.event),
    "output:1",
    "first",
  );
  await ticks(2);
  equal(
    codeOf(call),
    "complete",
    "settled while the closure notice was unread",
  );
  equal(
    (await call.output.next())?.event.kind,
    "complete",
    "closure notice suppressed",
  );
  equal(
    call.control.boundaryFailure()?.kind,
    "selected-binding-late",
    "evidence",
  );
});

type StartFn = Parameters<typeof Invocation.create>[2];

test("input a provider never took is discarded, and only its first closure is reported", async () => {
  const limits = invocationLimits();
  assert(!isBoundaryFailure(limits), "limits");
  for (const settles of [false, true]) {
    let start = (): void => undefined;
    const queued = new Promise<void>((resolve) => (start = resolve));
    let late: Promise<Json | undefined> | undefined;
    const call = Invocation.create(limits, undefined, async (io) => {
      await queued;
      if (settles) {
        // A provider may keep its handle after it reported success.
        late = ticks(2).then(() => io.receive());
        return COMPLETE;
      }
      io.closeInput();
      late = io.receive();
      await io.send(Json.of("1"));
      io.closeInput();
      await io.send(Json.of("2"));
      return COMPLETE;
    });
    equal(await call.input.send(Json.of("7")), "accepted", "queued");
    start();
    equal(
      await transcript(call, [], false),
      settles
        ? ["complete"]
        : ["input-closed", "output:1", "output:2", "complete"],
      "events",
    );
    assert(late !== undefined, "the provider read again");
    equal(await late, undefined, "the untaken value is gone");
    equal(call.control.undeliveredInputs(), 1, "and stays counted");
  }
});

test("an invalid provider outcome settles ERR_EXECUTION_FAILED instead of stranding the attempt", async () => {
  const limits = invocationLimits();
  assert(!isBoundaryFailure(limits), "limits");
  const invalid: unknown[] = [
    undefined,
    null,
    7,
    {},
    { kind: "bogus" },
    { kind: "error" },
    { kind: "error", error: { code: "x" } },
  ];
  for (const value of invalid) {
    const call = Invocation.create(
      limits,
      undefined,
      async () => value as Outcome,
    );
    const label = String(JSON.stringify(value));
    equal(await transcript(call), ["error:ERR_EXECUTION_FAILED"], label);
    equal(
      call.control.boundaryFailure()?.kind,
      "invalid-outcome",
      `${label} evidence`,
    );
    assert(
      call.control.diagnostic() === value,
      `${label} kept as a local diagnostic`,
    );
  }
  const sync = Invocation.create(
    limits,
    undefined,
    (() => undefined) as unknown as StartFn,
  );
  equal(
    await transcript(sync),
    ["error:ERR_EXECUTION_FAILED"],
    "a start function returning no promise",
  );
  equal(
    sync.control.boundaryFailure()?.kind,
    "invalid-outcome",
    "sync evidence",
  );
  const provider: BindingInvoker = {
    handleInvoke: async () => ({ kind: "error" }) as unknown as Outcome,
    handlePreflight: async () => ({ kind: "answer", challenge: null }),
  };
  const admission = invokeBinding(provider, {
    interface: VIEW,
    binding: "echo.b",
    context: undefined,
  });
  assert(admission.status === "admitted", "admitted");
  equal(
    await transcript(admission.value),
    ["error:ERR_EXECUTION_FAILED"],
    "through a checked binding call",
  );
  equal(
    admission.value.control.boundaryFailure()?.kind,
    "invalid-outcome",
    "binding call evidence",
  );
});

// ---- delegation over scripted peers

function scripted(frames: readonly string[]): {
  connect: Connect;
  written: string[];
} {
  const written: string[] = [];
  const connect: Connect = () => {
    let i = 0;
    return {
      write: async (frame) => {
        written.push(frame);
        return "accepted";
      },
      end: () => undefined,
      read: async () => frames[i++],
      abort: () => undefined,
    };
  };
  return { connect, written };
}

async function remoteRun(
  frames: readonly string[],
  address: OperationAddress = op("echo"),
): Promise<{ events: string[]; finding?: string; pointer?: string }> {
  const call = invoke(
    new RemoteOperationInvoker(scripted(frames)),
    request(address),
  );
  const events = await transcript(call);
  const evidence = call.control.boundaryFailure();
  return { events, finding: evidence?.kind, pointer: evidence?.pointer };
}

test("delegate refuses frame-protocol violations and keeps the prefix", async () => {
  const out1 = '{"kind":"output","binding":"echo.b","value":1}';
  const cases: [readonly string[], string[], OperationAddress?][] = [
    [['{"kind":"output","value":1}'], ["error:ERR_FRAME_PROTOCOL"]],
    [
      [out1, '{"kind":"complete","binding":"echo.b"}'],
      ["binding:echo.b", "output:1", "error:ERR_FRAME_PROTOCOL"],
    ],
    [['{"kind":"complete","extra":1}'], ["error:ERR_FRAME_PROTOCOL"]],
    [['{"kind":"complete","kind":"complete"}'], ["error:ERR_FRAME_PROTOCOL"]],
    [
      ['{"kind":"output","binding":"","value":1}'],
      ["error:ERR_FRAME_PROTOCOL"],
    ],
    [['{"kind":"error","error":{"code":""}}'], ["error:ERR_FRAME_PROTOCOL"]],
    [["not json"], ["error:ERR_FRAME_PROTOCOL"]],
    [
      ['{"kind":"complete","binding":"null.b"}'],
      ["error:ERR_FRAME_PROTOCOL"],
      bind("echo.b"),
    ],
  ];
  for (const [frames, expected, address] of cases) {
    const { events, finding } = await remoteRun(frames, address);
    equal(events, expected, frames.join(" "));
    equal(finding, "frame-protocol", "local evidence");
  }
});

test("outer loss is ERR_TRANSPORT_CLOSED with local evidence; an inner one is relayed", async () => {
  const lost = await remoteRun([
    '{"kind":"output","binding":"echo.b","value":1}',
  ]);
  equal(
    lost.events,
    ["binding:echo.b", "output:1", "error:ERR_TRANSPORT_CLOSED"],
    "prefix kept",
  );
  equal(lost.finding, "outer-transport-loss", "this hop lost the exchange");
  const inner = await remoteRun([
    '{"kind":"error","binding":"echo.b","error":{"code":"ERR_TRANSPORT_CLOSED"}}',
  ]);
  equal(
    inner.events,
    ["binding:echo.b", "error:ERR_TRANSPORT_CLOSED"],
    "relayed terminal",
  );
  equal(inner.finding, undefined, "no local loss");
});

test("delegate relays exact error data and checks challenges after output", async () => {
  const nul = await remoteRun([
    '{"kind":"error","binding":"echo.b","error":{"code":"app.x","data":null}}',
  ]);
  equal(nul.events, ["binding:echo.b", "error:app.x:null"], "present null");
  const late = await remoteRun([
    '{"kind":"output","binding":"echo.b","value":1}',
    '{"kind":"error","error":{"code":"CONTEXT_REQUIRED","data":{"message":"m","schema":{}}}}',
  ]);
  equal(
    late.events,
    ["binding:echo.b", "output:1", "error:ERR_EXECUTION_FAILED"],
    "converted",
  );
  equal(late.finding, "challenge-after-output", "evidence");
  equal(late.pointer, "/error", "the whole error is refused");
});

test("delegate writes the open frame by exact splice and never connects twice", async () => {
  const script = scripted(['{"kind":"complete","binding":"echo.b"}']);
  let connections = 0;
  const connect: Connect = (signal) => {
    connections++;
    return script.connect(signal);
  };
  const call = invoke(
    new RemoteOperationInvoker({ connect }),
    request(op("echo", ["echo.b"]), GRANTED_CONTEXT),
  );
  equal(await transcript(call), ["binding:echo.b", "complete"], "transcript");
  equal(
    script.written[0],
    `{"kind":"open","input":{"interface":${DOCUMENT_TEXT},"operation":"echo","selection":["echo.b"],"context":${GRANTED_CONTEXT}}}`,
    "open frame",
  );
  equal(connections, 1, "one exchange");
});

test("a failed connection is an outer loss with the cause kept locally", async () => {
  const cause = new Error("synthetic connect failure");
  const call = invoke(
    new RemoteOperationInvoker({
      connect: () => {
        throw cause;
      },
    }),
    request(op("echo")),
  );
  equal(await transcript(call), ["error:ERR_TRANSPORT_CLOSED"], "transcript");
  equal(
    call.control.boundaryFailure()?.kind,
    "outer-transport-loss",
    "evidence",
  );
  assert(call.control.diagnostic() === cause, "local diagnostic");
});

const OUT1 = '{"kind":"output","binding":"echo.b","value":1}';
/** A carrier wait that never settles. */
const pending = (): Promise<never> => new Promise<never>(() => undefined);

/** A carrier whose read ignores its signal and whose abort only counts, so the delegate must bound itself. */
function stubCarrier(
  read: (i: number) => Promise<string | undefined>,
  write: (frame: string) => Promise<"accepted" | "closed"> = async () =>
    "accepted",
): { connect: Connect; written: string[]; counts: { aborts: number } } {
  const written: string[] = [];
  const counts = { aborts: 0 };
  const connect: Connect = () => {
    let i = 0;
    return {
      write: (frame) => {
        written.push(frame);
        return write(frame);
      },
      end: () => undefined,
      read: () => read(i++),
      abort: () => {
        counts.aborts++;
      },
    };
  };
  return { connect, written, counts };
}

test("delegate: an input write rejection while a read is pending is an outer loss, not a hang", async () => {
  const cause = new Error("synthetic write failure");
  const carrier = stubCarrier(
    (i) => (i === 0 ? Promise.resolve(OUT1) : pending()),
    async (frame) => {
      if (frame.startsWith('{"kind":"input"')) throw cause;
      return "accepted";
    },
  );
  const call = invoke(
    new RemoteOperationInvoker({ connect: carrier.connect }),
    request(op("echo")),
  );
  const first = await call.output.next();
  equal(
    first === undefined ? undefined : [first.binding, describe(first.event)],
    ["echo.b", "output:1"],
    "first frame",
  );
  equal(await call.input.send(Json.of("2")), "accepted", "accepted locally");
  const last = await call.output.next();
  equal(
    last === undefined ? undefined : describe(last.event),
    "error:ERR_TRANSPORT_CLOSED",
    "the pending read ended",
  );
  equal(
    call.control.boundaryFailure()?.kind,
    "outer-transport-loss",
    "evidence",
  );
  const evidence = call.control.diagnostic() as RemoteInputEvidence;
  assert(
    evidence.cause === cause,
    "the rejection is kept locally, not swallowed",
  );
  equal([evidence.written, evidence.unwritten], [0, 1], "no made-up delivery");
  equal(carrier.counts.aborts, 1, "carrier released once");
  equal(await call.output.next(), undefined, "exhausted");
});

test("delegate: a rejecting carrier read or open write is an outer loss, not an execution failure", async () => {
  const cause = new Error("synthetic carrier failure");
  const cases: [string, ReturnType<typeof stubCarrier>, string[]][] = [
    [
      "read",
      stubCarrier((i) =>
        i === 0 ? Promise.resolve(OUT1) : Promise.reject(cause),
      ),
      ["binding:echo.b", "output:1", "error:ERR_TRANSPORT_CLOSED"],
    ],
    [
      "open",
      stubCarrier(
        () => pending(),
        () => Promise.reject(cause),
      ),
      ["error:ERR_TRANSPORT_CLOSED"],
    ],
  ];
  for (const [name, carrier, expected] of cases) {
    const call = invoke(
      new RemoteOperationInvoker({ connect: carrier.connect }),
      request(op("echo")),
    );
    equal(await transcript(call), expected, `${name}: prefix kept`);
    equal(
      call.control.boundaryFailure()?.kind,
      "outer-transport-loss",
      `${name}: evidence`,
    );
    assert(
      (call.control.diagnostic() as RemoteInputEvidence).cause === cause,
      `${name}: cause kept locally`,
    );
    equal(carrier.counts.aborts, 1, `${name}: carrier released`);
  }
});

test("delegate settles before carrier cleanup can re-enter cancellation", async () => {
  for (const [reply, expected] of [
    ['{"kind":"complete"}', "complete"],
    ['{"kind":"error","error":{"code":"example.failed"}}', "example.failed"],
    [undefined, "ERR_TRANSPORT_CLOSED"],
  ] as const) {
    const cleanup: string[] = [];
    let reads = 0;
    let call: Invocation;
    const observe = (name: string): void => {
      cleanup.push(name, codeOf(call) ?? "pending");
      call.control.cancel();
      throw new Error("cleanup failed");
    };
    const connect: Connect = () => ({
      write: async () => "accepted",
      read: async () => (reads++ === 0 ? OUT1 : reply),
      end: () => observe("end"),
      abort: () => observe("abort"),
    });
    call = invoke(new RemoteOperationInvoker({ connect }), request(op("echo")));
    const last = expected === "complete" ? expected : `error:${expected}`;
    equal(
      await transcript(call, [], false),
      ["binding:echo.b", "output:1", last],
      "the committed output precedes the outcome",
    );
    equal(
      cleanup,
      reply === undefined
        ? ["abort", expected]
        : ["end", expected, "abort", expected],
      "each cleanup callback sees the settled outcome",
    );
    equal(reads, 2, "a single relay reads the output and the terminal or loss");
  }
});

test("delegate releases the carrier after a terminal and after loss, without cancelling a success", async () => {
  const kind = new FixtureKind();
  const hop = loopback((end) =>
    serveOperationInvoker(new DefaultOperationInvoker(kind), end, HOST),
  );
  const call = invoke(
    new RemoteOperationInvoker({ connect: hop.connect }),
    request(op("echo")),
  );
  equal(
    await transcript(call, ["1", "2"]),
    ["binding:echo.b", "output:1", "output:2", "complete"],
    "success",
  );
  await ticks(3);
  equal(codeOf(call), "complete", "release did not cancel the success");
  equal(
    [hop.stats.connections, hop.stats.aborts],
    [1, 1],
    "one exchange, released once after its terminal",
  );
  equal(
    [kind.calls, kind.live],
    [1, 0],
    "the served attempt ran once and finished",
  );

  const lost = stubCarrier((i) => Promise.resolve(i === 0 ? OUT1 : undefined));
  const lossCall = invoke(
    new RemoteOperationInvoker({ connect: lost.connect }),
    request(op("echo")),
  );
  equal(
    await transcript(lossCall),
    ["binding:echo.b", "output:1", "error:ERR_TRANSPORT_CLOSED"],
    "loss",
  );
  equal(lost.counts.aborts, 1, "released after loss");
});

test("delegate checks a named binding against the addressed operation and the interface", async () => {
  const cases: [string, OperationAddress][] = [
    ["null.b", op("echo")],
    ["nope", op("echo")],
    ["missing", bind("missing")],
    ["pair.b", op("pair", ["pair.a"])],
  ];
  for (const [binding, address] of cases) {
    const { events, finding } = await remoteRun(
      [`{"kind":"complete","binding":${JSON.stringify(binding)}}`],
      address,
    );
    equal(events, ["error:ERR_FRAME_PROTOCOL"], binding);
    equal(finding, "frame-protocol", `${binding} evidence`);
  }
  const alias = await remoteRun(
    ['{"kind":"complete","binding":"echo.b"}'],
    op("repeat"),
  );
  equal(
    alias.events,
    ["binding:echo.b", "complete"],
    "an alias names its operation's binding",
  );
});

test("error size refusal precedes reading selection advice", async () => {
  const base =
    '{"code":"ERR_BINDING_SELECTION_REQUIRED","data":{"candidates":["echo.b","pair.b"],"more":""}}';
  for (const size of [256, 257]) {
    const text = base.replace('""', '"' + "x".repeat(size - base.length) + '"');
    equal(utf8Length(text), size, "exact boundary");
    const peer = scripted([`{"kind":"error","error":${text}}`]);
    const call = invoke(
      new RemoteOperationInvoker({
        connect: peer.connect,
        limits: { maxErrorBytes: 256 },
      }),
      request(op("pair")),
    );
    equal(
      await transcript(call),
      size === 256
        ? ["error:ERR_FRAME_PROTOCOL"]
        : ["error:ERR_EXECUTION_FAILED"],
      "only an admissible terminal is examined for candidates",
    );
    equal(
      call.control.boundaryFailure()?.kind,
      size === 256 ? "frame-protocol" : "terminal-resource-limit",
      "keep the host's size finding",
    );
  }
});

test("selection advice can only offer alternatives for the addressed operation", async () => {
  const both = '{"candidates":["pair.b","pair.a"],"extra":9007199254740993}';
  for (const [address, data, valid] of [
    [op("pair"), both, true],
    // Extensions are opaque, including repeated names. Require a single
    // candidates member after decoding the name, wherever it appears.
    [
      op("pair"),
      '{"extra":9007199254740993.00,"cand\\u0069dates":[ "pair.b", "pair.a" ],"extr\\u0061":null}',
      true,
    ],
    [
      op("pair"),
      '{"other":{"candidates":null},"candidates":["pair.b","pair.a"]}',
      true,
    ],
    [op("pair"), '{"other":{"candidates":["pair.b","pair.a"]}}', false],
    [
      op("pair"),
      '{"candidates":null,"cand\\u0069dates":["pair.b","pair.a"]}',
      false,
    ],
    [op("pair"), '{"candidates":["pair.b","pair.a"],"candidates":null}', false],
    [
      op("pair"),
      '{"candidates":["pair.a","pair.b"],"candidates":["pair.a","pair.b"]}',
      false,
    ],
    [op("pair"), '{"candidates":["pair.a","pair.\\u0061"]}', false],
    [bind("pair.a"), both, false],
    [op("pair", ["pair.a", "pair.b"]), both, false],
    [op("missing"), both, false],
    [op("repeat"), both, false],
    [op("pair"), '{"candidates":["pair.a","echo.b"]}', false],
    [op("pair"), '{"candidates":["pair.a","missing"]}', false],
    [op("pair"), '{"candidates":["pair.a","pair.a"]}', false],
    [op("pair"), '{"candidates":["pair.a"]}', false],
    [op("pair"), '{"candidates":[["pair.a"],"pair.b"]}', false],
    [op("pair"), '{"candidates":[null,"pair.b"]}', false],
    [op("pair"), "null", false],
  ] as const) {
    const label = JSON.stringify(address) + " " + data;
    const error = InvocationError.of(
      "ERR_BINDING_SELECTION_REQUIRED",
      Json.of(data),
    );
    const text = error.toText();
    const { events, finding } = await remoteRun(
      [`{"kind":"error","error":${text}}`],
      address,
    );
    equal(
      events,
      valid
        ? [`error:ERR_BINDING_SELECTION_REQUIRED:${data}`]
        : ["error:ERR_FRAME_PROTOCOL"],
      label,
    );
    equal(finding, valid ? undefined : "frame-protocol", label);
    let calls = 0;
    const provider: OperationInvoker = {
      invoke: () => {
        throw new Error("unexpected invocation");
      },
      preflight: () => {
        calls++;
        return {
          status: "admitted",
          value: Promise.resolve({ kind: "error", error } as const),
        };
      },
    };
    const served = servePreflight(provider, HOST);
    const expected = valid ? text : '{"code":"ERR_EXECUTION_FAILED"}';
    for (const preflight of [
      served,
      async () => ({ kind: "error", text }) as const,
    ]) {
      let sends = 0;
      const replies: unknown[] = [];
      const remote = new RemoteOperationInvoker({
        ...scripted([]),
        preflight: async (input, signal) => {
          sends++;
          const reply = await preflight(input, signal);
          if (preflight === served) replies.push(reply);
          return reply;
        },
      });
      const advice = remote.preflight(request(address));
      if (advice.status === "refused") throw new Error(label);
      const response = await advice.value;
      equal(
        response.kind === "error" && response.error.toText(),
        expected,
        label,
      );
      if (preflight === served)
        equal(replies, [{ kind: "error", text: expected }], label);
      equal(sends, 1, "one question to the peer");
    }
    equal(calls, 1, "one call to the custom provider");
  }
});

test("a reported binding must be possible for the entire ordered selection", async () => {
  for (const [keys, valid] of [
    [["echo.b", "missing"], false],
    [["missing", "echo.b"], false],
    [["echo.b", "null.b"], false],
    [["null.b", "echo.b"], false],
    [["echo.b", "echo.b"], true],
    [["echo.b"], true],
  ] as const) {
    const address = op("repeat", [...keys]);
    const label = keys.join(",");
    const { events, finding } = await remoteRun(
      ['{"kind":"complete","binding":"echo.b"}'],
      address,
    );
    equal(
      events,
      valid ? ["binding:echo.b", "complete"] : ["error:ERR_FRAME_PROTOCOL"],
      label,
    );
    equal(finding, valid ? undefined : "frame-protocol", label);
    let attempts = 0;
    const remote = new RemoteOperationInvoker({
      ...scripted([]),
      preflight: async () => {
        attempts++;
        return {
          kind: "result",
          text: '{"binding":"echo.b","challenge":null}',
        };
      },
    });
    const advice = remote.preflight(request(address));
    if (advice.status === "refused") throw new Error(label);
    const answer = await advice.value;
    equal(attempts, 1, label);
    equal(
      answer.kind === "error" ? answer.error.code : answer.binding,
      valid ? "echo.b" : "ERR_EXECUTION_FAILED",
      label,
    );
  }
});

test("remote preflight checks the answered binding and classifies carrier failures", async () => {
  const answer = async (preflight: PreflightCarrier): Promise<string> => {
    const invoker = new RemoteOperationInvoker({
      connect: () => {
        throw new Error("unused");
      },
      preflight,
    });
    const admission = invoker.preflight(request(op("echo")));
    if (admission.status === "refused")
      return `refused:${admission.failure.kind}`;
    const result = await admission.value;
    return result.kind === "error"
      ? `error:${result.error.code}`
      : `${result.binding}:${result.challenge === null ? "null" : "challenge"}`;
  };
  const named =
    (binding: string): PreflightCarrier =>
    async () => ({
      kind: "result",
      text: `{"binding":${JSON.stringify(binding)},"challenge":null}`,
    });
  equal(await answer(named("echo.b")), "echo.b:null", "consistent");
  equal(
    await answer(named("null.b")),
    "error:ERR_EXECUTION_FAILED",
    "a binding of another operation",
  );
  equal(
    await answer(named("nope")),
    "error:ERR_EXECUTION_FAILED",
    "a binding outside the interface",
  );
  equal(
    await answer(async () => {
      throw new Error("synthetic preflight failure");
    }),
    "error:ERR_TRANSPORT_CLOSED",
    "a rejecting carrier",
  );
  equal(
    await answer(async () => ({ kind: "lost" })),
    "error:ERR_TRANSPORT_CLOSED",
    "a lost carrier",
  );
});

test("addresses with escaped lone surrogates are refused at admission and in open frames", async () => {
  const lone: OperationAddress[] = [
    op("\uD800"),
    bind("\uDC00x"),
    op("echo", ["echo.b", "\uD800"]),
  ];
  const invokers: [string, OperationInvoker][] = [
    ["local", local().invoker],
    ["remote", new RemoteOperationInvoker(scripted([]))],
  ];
  for (const [name, invoker] of invokers) {
    for (const address of lone) {
      const invoked = invoker.invoke(request(address));
      equal(
        invoked.status === "refused" ? invoked.failure.kind : invoked.status,
        "unpaired-string",
        `${name} invoke`,
      );
      const preflighted = invoker.preflight(request(address));
      equal(
        preflighted.status === "refused"
          ? preflighted.failure.kind
          : preflighted.status,
        "unpaired-string",
        `${name} preflight`,
      );
    }
  }
  const { kind } = local();
  const binding = { interface: VIEW, binding: "\uD800", context: undefined };
  equal(
    [
      invokeBinding(kind, binding).status,
      preflightBinding(kind, binding).status,
    ],
    ["refused", "refused"],
    "binding calls",
  );

  const open = (address: string): string =>
    `{"kind":"open","input":{"interface":${DOCUMENT_TEXT},${address}}}`;
  const frames: [string, string][] = [
    ['"operation":"\\ud800"', "/input/operation"],
    ['"binding":"\\udc00"', "/input/binding"],
    [
      '"operation":"echo","selection":["echo.b","\\ud800"]',
      "/input/selection/1",
    ],
  ];
  for (const [address, pointer] of frames) {
    const decoded = decodeInputFrame(open(address));
    equal(
      isBoundaryFailure(decoded)
        ? [decoded.kind, decoded.pointer]
        : decoded.kind,
      ["unpaired-string", pointer],
      address,
    );
  }
  equal(
    decodeInputFrame(open('"operation":"\\ud83d\\ude00"')).kind,
    "open",
    "an escaped pair is a scalar value",
  );
  const hop = loopback((end) =>
    serveOperationInvoker(local().invoker, end, HOST),
  );
  const client = await hop.connect(new AbortController().signal);
  await client.write(open('"operation":"\\ud800"'));
  equal(
    await readAll(() => client.read()),
    ['{"kind":"error","error":{"code":"ERR_FRAME_PROTOCOL"}}'],
    "the serving host refuses the frame",
  );
});

// ---- nested delegation

test("nested: inner loss arrives as a relayed terminal, outer loss as local evidence", async () => {
  const expected = [
    "binding:server.b",
    "input-closed",
    "output:0",
    "error:ERR_TRANSPORT_CLOSED",
  ];
  const direct = loopback(delegateFixture, { loseAfterFrames: 2 });
  const outer = invoke(
    new RemoteOperationInvoker({ connect: direct.connect }),
    request(op("server")),
  );
  equal(await transcript(outer), expected, "outer loss transcript");
  equal(
    outer.control.boundaryFailure()?.kind,
    "outer-transport-loss",
    "lost here",
  );
  equal(direct.stats.connections, 1, "no reconnect or replay");

  const innerHop = loopback(delegateFixture, { loseAfterFrames: 2 });
  const inner = new RemoteOperationInvoker({ connect: innerHop.connect });
  const outerHop = loopback((end) => serveOperationInvoker(inner, end, HOST));
  const nested = invoke(
    new RemoteOperationInvoker({ connect: outerHop.connect }),
    request(op("server")),
  );
  equal(await transcript(nested), expected, "inner loss transcript");
  equal(
    nested.control.boundaryFailure(),
    undefined,
    "lost at the inner hop, not here",
  );
  equal(innerHop.stats.connections, 1, "inner hop not replayed");
});

test("nested: a preselection terminal crosses a serving hop unnamed and exact, and selects nothing", async () => {
  const cases: [string, string, string | undefined][] = [
    [
      '{"kind":"error","error":{"code":"ERR_REFUSED"}}',
      "error:ERR_REFUSED",
      undefined,
    ],
    [
      '{"kind":"error","error":{"code":"app.failed","data":{"n":9007199254740993}}}',
      'error:app.failed:{"n":9007199254740993}',
      undefined,
    ],
    [
      `{"kind":"error","error":{"code":"CONTEXT_REQUIRED","data":${CHALLENGE_TEXT}}}`,
      `error:CONTEXT_REQUIRED:${CHALLENGE_TEXT}`,
      undefined,
    ],
    // The inner hop refuses an unnamed success; the outer hop relays that refusal, which is not its own finding.
    ['{"kind":"complete"}', "error:ERR_FRAME_PROTOCOL", "frame-protocol"],
  ];
  for (const [frame, expected, innerFinding] of cases) {
    const script = scripted([frame]);
    const served: Invocation[] = [];
    const inner = new RemoteOperationInvoker({ connect: script.connect });
    const capturing: OperationInvoker = {
      invoke: (req, options) => {
        const admission = inner.invoke(req, options);
        if (admission.status === "admitted") served.push(admission.value);
        return admission;
      },
      preflight: (req, options) => inner.preflight(req, options),
    };
    const hop = loopback((end) => serveOperationInvoker(capturing, end, HOST));
    const outer = invoke(
      new RemoteOperationInvoker({ connect: hop.connect }),
      request(op("pair")),
    );
    equal(await transcript(outer), [expected], `${frame}: outer transcript`);
    equal(
      outer.control.boundaryFailure(),
      undefined,
      `${frame}: nothing found at the outer hop`,
    );
    equal(served.length, 1, `${frame}: one served attempt`);
    const servedCall = served[0];
    equal(
      servedCall?.control.boundaryFailure()?.kind,
      innerFinding,
      `${frame}: inner evidence`,
    );
    equal(
      [hop.stats.connections, script.written.length > 0],
      [1, true],
      `${frame}: one exchange per hop, opened once`,
    );
  }

  // The serving hop writes the terminal it relays unnamed, byte for byte.
  const refusing = new RemoteOperationInvoker(
    scripted(['{"kind":"error","error":{"code":"ERR_REFUSED","data":null}}']),
  );
  const stub = stubEnd((i) =>
    i === 0 ? Promise.resolve(openFrame("pair")) : pending(),
  );
  await serveOperationInvoker(refusing, stub.end, HOST);
  equal(
    stub.written,
    ['{"kind":"error","error":{"code":"ERR_REFUSED","data":null}}'],
    "no binding invented at the serving hop",
  );
  assert(stub.state.ended, "output ended");
});

// ---- serving adapter

async function readAll(
  read: () => Promise<string | undefined>,
): Promise<string[]> {
  const frames: string[] = [];
  for (let frame = await read(); frame !== undefined; frame = await read())
    frames.push(frame);
  return frames;
}

test("serve reports malformed opening and mid-stream frames as ERR_FRAME_PROTOCOL", async () => {
  const hop = loopback((end) =>
    serveOperationInvoker(local().invoker, end, HOST),
  );
  const bad = await hop.connect(new AbortController().signal);
  await bad.write(
    `{"kind":"open","input":{"interface":${DOCUMENT_TEXT},"operation":"echo","binding":"echo.b"}}`,
  );
  equal(
    await readAll(() => bad.read()),
    ['{"kind":"error","error":{"code":"ERR_FRAME_PROTOCOL"}}'],
    "both addressing forms",
  );

  const mid = await hop.connect(new AbortController().signal);
  await mid.write(
    `{"kind":"open","input":{"interface":${DOCUMENT_TEXT},"operation":"echo"}}`,
  );
  await mid.write('{"kind":"input","value":1}');
  await mid.write('{"kind":"bogus"}');
  const frames = await readAll(() => mid.read());
  const last = frames[frames.length - 1] ?? "";
  assert(
    last.startsWith('{"kind":"error"') &&
      last.endsWith('"error":{"code":"ERR_FRAME_PROTOCOL"}}'),
    `terminal: ${last}`,
  );
  assert(
    frames.every((frame, i) => i === 0 || !frame.includes('"binding"')),
    "binding only on the first frame",
  );
});

const openFrame = (operation: string): string =>
  `{"kind":"open","input":{"interface":${DOCUMENT_TEXT},"operation":${JSON.stringify(operation)}}}`;

/** A scripted server end. Its signal never aborts, so serve must bound its own waits. */
function stubEnd(
  read: (i: number) => Promise<string | undefined>,
  write: (
    frame: string,
    i: number,
  ) => Promise<"accepted" | "closed"> = async () => "accepted",
): { end: FrameServerEnd; written: string[]; state: { ended: boolean } } {
  const written: string[] = [];
  const state = { ended: false };
  let reads = 0;
  const end: FrameServerEnd = {
    read: () => read(reads++),
    write: (frame) => {
      written.push(frame);
      return write(frame, written.length - 1);
    },
    end: () => {
      state.ended = true;
    },
    signal: new AbortController().signal,
  };
  return { end, written, state };
}

test("serve fails an oversized input instead of dropping it", async () => {
  const kind = new FixtureKind();
  const hop = loopback((end) =>
    serveOperationInvoker(new DefaultOperationInvoker(kind), end, {
      ...HOST,
      limits: { maxValueBytes: 2 },
    }),
  );
  const call = invoke(
    new RemoteOperationInvoker({ connect: hop.connect }),
    request(op("echo")),
  );
  equal(
    await transcript(call, ["123"]),
    ["binding:echo.b", "error:ERR_EXECUTION_FAILED"],
    "terminal, not silence",
  );
  await ticks(3);
  equal(
    [kind.effects, kind.live],
    [0, 0],
    "nothing echoed and the attempt released",
  );
});

test("serve keeps a winning terminal when a violation arrives after it", async () => {
  let outputWritten = (): void => undefined;
  const written = new Promise<void>((resolve) => {
    outputWritten = resolve;
  });
  const stub = stubEnd(
    async (i) => {
      if (i === 0) return openFrame("null");
      if (i > 1) return pending();
      // Arrives after the provider settled COMPLETE, while its output frame is still being written.
      await written;
      await tick();
      return '{"kind":"bogus"}';
    },
    async (_frame, i) => {
      if (i === 0) {
        outputWritten();
        await ticks(3);
      }
      return "accepted";
    },
  );
  await serveOperationInvoker(local().invoker, stub.end, HOST);
  equal(
    stub.written,
    [
      '{"kind":"output","binding":"null.b","value":null}',
      '{"kind":"complete"}',
    ],
    "the completion stands",
  );
  assert(stub.state.ended, "output ended");
});

test("serve completes input on a close frame: a read that ends first is transport loss", async () => {
  const served = async (operation: string, ...frames: string[]) => {
    const { invoker, kind } = local();
    const stub = stubEnd((i) =>
      Promise.resolve([openFrame(operation), ...frames][i]),
    );
    await serveOperationInvoker(invoker, stub.end, HOST);
    await ticks(3);
    equal(kind.live, 0, "provider released");
    return stub.written;
  };
  const value = '{"kind":"input","value":1}';
  equal(
    await served("count", value, '{"kind":"close"}'),
    ['{"kind":"output","binding":"count.b","value":1}', '{"kind":"complete"}'],
    "completed input: the stream's end changes nothing",
  );
  const lost = [
    '{"kind":"error","binding":"count.b","error":{"code":"ERR_TRANSPORT_CLOSED"}}',
  ];
  equal(await served("count", value), lost, "broken off after a value");
  equal(await served("count"), lost, "broken off before any value");

  // Once the provider has closed input there is none left to break off.
  const stub = stubEnd(async (i) => {
    if (i === 0) return openFrame("early-close");
    while (stub.written.length === 0) await tick();
    return undefined;
  });
  await serveOperationInvoker(local().invoker, stub.end, HOST);
  equal(
    stub.written,
    [
      '{"kind":"input_closed","binding":"early-close.b"}',
      '{"kind":"output","value":7}',
      '{"kind":"complete"}',
    ],
    "an end after input_closed changes nothing",
  );
});

test("serve drops a late value and a late text that is no frame at all, and still refuses other late frames", async () => {
  const dropped = [
    '{"kind":"input","value":1}',
    '{"kind":"input","value":',
    "[]",
    '{"kind":"close"}',
  ];
  const refused = [openFrame("server"), '{"kind":"rewind"}'];
  for (const late of [...dropped, ...refused]) {
    let read = false;
    const stub = stubEnd(
      async (i) => {
        if (i === 0) return openFrame("server");
        if (i > 1) return pending();
        while (stub.written.length === 0) await tick();
        read = true;
        return late;
      },
      async (_frame, i) => {
        // The unread outputs hold the provider, so the attempt is still running when the message is read.
        if (i === 0) await ticks(20);
        return "accepted";
      },
    );
    await serveOperationInvoker(local().invoker, stub.end, HOST);
    assert(read, `${late}: read`);
    equal(
      stub.written[0],
      '{"kind":"input_closed","binding":"server.b"}',
      late,
    );
    const terminal = JSON.parse(stub.written.at(-1)!) as {
      kind: string;
      error?: { code: string };
    };
    if (refused.includes(late)) {
      equal(terminal.error?.code, "ERR_FRAME_PROTOCOL", late);
    } else {
      equal(terminal.kind, "complete", late);
      equal(
        stub.written.length,
        25,
        `${late}: input_closed, 23 outputs, complete`,
      );
    }
  }
});

test("serve releases its attempt when the carrier rejects, including while reads are pending", async () => {
  const cause = new Error("synthetic server carrier failure");
  const flood = local();
  const writes = stubEnd(
    (i) => (i === 0 ? Promise.resolve(openFrame("flood")) : pending()),
    async (_frame, i) => {
      if (i >= 2) throw cause;
      return "accepted";
    },
  );
  await serveOperationInvoker(flood.invoker, writes.end, HOST);
  await ticks(3);
  equal(writes.written.length, 3, "no write after the rejected one");
  equal(flood.kind.live, 0, "provider released after a rejected write");
  assert(writes.state.ended, "output ended after a rejected write");

  const park = local();
  const reads = stubEnd((i) =>
    i === 0
      ? Promise.resolve(openFrame("park"))
      : tick().then(() => Promise.reject(cause)),
  );
  await serveOperationInvoker(park.invoker, reads.end, HOST);
  await ticks(3);
  equal(
    reads.written,
    [
      '{"kind":"error","binding":"park.b","error":{"code":"ERR_TRANSPORT_CLOSED"}}',
    ],
    "a rejected read while output is pending is transport loss, not cancellation",
  );
  equal(park.kind.live, 0, "provider released after a rejected read");
  assert(reads.state.ended, "output ended after a rejected read");

  // The caller's cancellation is the host aborting the exchange: no frame follows it.
  const cancelled = local();
  const withdrawal = new AbortController();
  const served: Invocation[] = [];
  const capturing: OperationInvoker = {
    invoke: (req, options) => {
      const admission = cancelled.invoker.invoke(req, options);
      if (admission.status === "admitted") served.push(admission.value);
      return admission;
    },
    preflight: (req, options) => cancelled.invoker.preflight(req, options),
  };
  const aborting = stubEnd((i) =>
    i === 0 ? Promise.resolve(openFrame("park")) : pending(),
  );
  const serving = serveOperationInvoker(
    capturing,
    { ...aborting.end, signal: withdrawal.signal },
    HOST,
  );
  await ticks(3);
  withdrawal.abort(new Error("synthetic withdrawal"));
  await serving;
  await ticks(3);
  equal(
    aborting.written,
    [],
    "nothing written after the exchange was withdrawn",
  );
  equal(
    served.map(codeOf),
    ["ERR_CANCELLED"],
    "the served attempt was cancelled",
  );
  equal(cancelled.kind.live, 0, "provider released after cancellation");

  const none = local();
  const early = stubEnd(() => Promise.reject(cause));
  await serveOperationInvoker(none.invoker, early.end, HOST);
  equal(
    [none.kind.calls, early.written.length],
    [0, 0],
    "a rejected first read starts nothing",
  );
  assert(early.state.ended, "output ended after a rejected first read");
});

test("describe stays value-exact", () => {
  equal(
    describe({ kind: "output", value: Json.of("9007199254740993") }),
    "output:9007199254740993",
    "exact",
  );
});

// ---- regressions: snapshots, settlement, release, identity, bounds and splicing

const admittedLimits = (): InvocationLimits => {
  const limits = invocationLimits();
  assert(!isBoundaryFailure(limits), "limits");
  return limits;
};

test("an unstable provider outcome is read once and settles a frozen terminal", async () => {
  // The kind stays "error" while the error getter changes on its second read. A second read
  // inside settlement used to throw there and strand the attempt without a terminal.
  const reads = { kind: 0, error: 0 };
  const unstable = {
    get kind(): string {
      reads.kind++;
      return "error";
    },
    get error(): InvocationError | undefined {
      reads.error++;
      return reads.error === 1 ? InvocationError.refused() : undefined;
    },
  };
  const call = Invocation.create(
    admittedLimits(),
    undefined,
    async () => unstable as unknown as Outcome,
  );
  equal(
    await transcript(call),
    ["error:ERR_REFUSED"],
    "the single reading settles",
  );
  equal([reads.kind, reads.error], [1, 1], "each getter read once");
  const outcome = call.control.outcome();
  assert(
    outcome !== undefined &&
      (outcome as unknown) !== unstable &&
      Object.isFrozen(outcome),
    "a frozen copy, not the provider's object",
  );
  assert(
    outcome.kind === "error" && Object.isFrozen(outcome.error),
    "the error is frozen too",
  );

  // A checked binding call must not see a reserved code on one read and something else on the next.
  let errorReads = 0;
  const provider: BindingInvoker = {
    handleInvoke: async () =>
      ({
        kind: "error",
        get error() {
          errorReads++;
          return errorReads === 1
            ? InvocationError.of("ERR_BINDING_SELECTION_REQUIRED")
            : InvocationError.refused();
        },
      }) as unknown as Outcome,
    handlePreflight: async () => ({ kind: "answer", challenge: null }),
  };
  const admission = invokeBinding(provider, {
    interface: VIEW,
    binding: "echo.b",
    context: undefined,
  });
  assert(admission.status === "admitted", "admitted");
  equal(
    await transcript(admission.value),
    ["error:ERR_EXECUTION_FAILED"],
    "the reserved code is refused",
  );
  equal(
    [admission.value.control.boundaryFailure()?.kind, errorReads],
    ["reserved-provider-code", 1],
    "decided on one read",
  );
});

test("settlement wakes a pending read even when removing the parent signal listener throws", async () => {
  const parent = new AbortController();
  Object.defineProperty(parent.signal, "removeEventListener", {
    value: () => {
      throw new Error("synthetic host failure");
    },
  });
  const { kind, invoker } = local();
  const call = invoke(invoker, request(op("park")), parent.signal);
  const reading = call.output.next();
  await tick();
  call.control.cancel();
  const frame = await reading;
  equal(
    frame === undefined ? undefined : describe(frame.event),
    "error:ERR_CANCELLED",
    "settled, not stranded",
  );
  await ticks(2);
  equal(kind.live, 0, "provider released");
});

test("closed input refuses before any size check, locally and at a serving host", async () => {
  const { invoker } = local({ maxValueBytes: 1 });
  const call = invoke(invoker, request(op("echo")));
  call.input.close();
  equal(
    await call.input.send(Json.of("123")),
    "closed",
    "closure wins over the size policy",
  );
  const unmeasured = Json.of("123");
  Object.defineProperty(unmeasured, "exceeds", {
    value() {
      throw new Error("size probe on closed input");
    },
  });
  equal(await call.input.send(unmeasured), "closed", "no size probe");
  equal(
    await transcript(call, [], false),
    ["binding:echo.b", "complete"],
    "transcript",
  );

  // A late input after half-close is dropped, even oversized or past the frame bound (unparsed).
  const late = [
    `{"kind":"input","value":"${"x".repeat(2000)}`,
    '{"kind":"input","value":123}',
  ];
  const stub = stubEnd((i) =>
    i === 0
      ? Promise.resolve(openFrame("echo"))
      : i === 1
        ? Promise.resolve('{"kind":"close"}')
        : i - 2 < late.length
          ? Promise.resolve(late[i - 2])
          : pending(),
  );
  await serveOperationInvoker(local().invoker, stub.end, {
    ...HOST,
    limits: { maxValueBytes: 2 },
  });
  equal(
    stub.written,
    ['{"kind":"complete","binding":"echo.b"}'],
    "the attempt completes",
  );
});

test("frames past the size bound are refused before parsing", async () => {
  for (const text of [
    "",
    "a",
    "é",
    "€",
    "😀",
    "\uD800",
    "\uDC00x",
    "a\uD83D",
  ]) {
    equal(
      utf8Length(text),
      new TextEncoder().encode(text).length,
      `UTF-8 count of ${JSON.stringify(text)}`,
    );
  }
  const limits = { maxValueBytes: 4, maxErrorBytes: 256 };
  // Unterminated: a parse would report frame-protocol, so this finding shows no parse happened.
  const unparsed = `{"kind":"output","binding":"echo.b","value":"${"x".repeat(4000)}`;
  const big = invoke(
    new RemoteOperationInvoker({
      connect: scripted([unparsed]).connect,
      limits,
    }),
    request(op("echo")),
  );
  equal(
    await transcript(big),
    ["error:ERR_EXECUTION_FAILED"],
    "refused unparsed",
  );
  equal(
    big.control.boundaryFailure()?.kind,
    "frame-resource-limit",
    "bounded, not parsed",
  );

  const small = invoke(
    new RemoteOperationInvoker({
      connect: scripted(['{"kind":"output","binding":"echo.b","value":12345}'])
        .connect,
      limits,
    }),
    request(op("echo")),
  );
  equal(
    await transcript(small),
    ["binding:echo.b", "error:ERR_EXECUTION_FAILED"],
    "a frame within the bound reaches the value policy",
  );
  equal(
    small.control.boundaryFailure()?.kind,
    "output-resource-limit",
    "value policy evidence",
  );

  const long = `"${"x".repeat(4000)}"`;
  const free = invoke(
    new RemoteOperationInvoker({
      connect: scripted([
        `{"kind":"output","binding":"echo.b","value":${long}}`,
        '{"kind":"complete"}',
      ]).connect,
    }),
    request(op("echo")),
  );
  equal(
    await transcript(free),
    ["binding:echo.b", `output:${long}`, "complete"],
    "without a value policy there is no frame bound",
  );

  const stub = stubEnd((i) =>
    i === 0
      ? Promise.resolve(openFrame("park"))
      : i === 1
        ? Promise.resolve(unparsed.replace("output", "input"))
        : pending(),
  );
  await serveOperationInvoker(local().invoker, stub.end, {
    ...HOST,
    limits: { maxValueBytes: 4 },
  });
  equal(
    stub.written,
    [
      '{"kind":"error","binding":"park.b","error":{"code":"ERR_EXECUTION_FAILED"}}',
    ],
    "refused unparsed at the serving host",
  );
});

test("a missing operation report requires a name that identifies no operation", async () => {
  const missing = "ERR_OPERATION_NOT_FOUND";
  for (const [address, code, valid] of [
    [op("missing"), missing, true],
    [op("missing", ["echo.b"]), missing, true],
    [op("echo"), missing, false],
    [op("pair"), missing, false],
    [op("repeat"), missing, false],
    [op("repeat", ["echo.b"]), missing, false],
    [op("pair", ["pair.a", "pair.b"]), missing, false],
    [op("foreign"), missing, false],
    [bind("echo.b"), missing, false],
    [bind("missing"), missing, false],
    [bind("missing"), "ERR_BINDING_NOT_FOUND", true],
    [op("foreign"), "ERR_BINDING_NOT_FOUND", true],
    [op("echo"), "app.failed", true],
  ] as const) {
    const label = code + " " + JSON.stringify(address);
    const error = InvocationError.of(code);
    const text = error.toText();
    const peer = scripted([`{"kind":"error","error":${text}}`]);
    const call = invoke(new RemoteOperationInvoker(peer), request(address));
    equal(
      await transcript(call),
      valid ? [`error:${code}`] : ["error:ERR_FRAME_PROTOCOL"],
      label,
    );
    equal(
      call.control.boundaryFailure(),
      valid ? undefined : { kind: "frame-protocol", pointer: "/error/code" },
      label,
    );

    let calls = 0;
    let starts = 0;
    const provider: OperationInvoker = {
      invoke: () => {
        starts++;
        throw new Error("unexpected invocation");
      },
      preflight: () => {
        calls++;
        return {
          status: "admitted",
          value: Promise.resolve({ kind: "error", error } as const),
        };
      },
    };
    const served = servePreflight(provider, HOST);
    const expected = valid ? text : '{"code":"ERR_EXECUTION_FAILED"}';
    for (const preflight of [
      served,
      async () => ({ kind: "error", text }) as const,
    ]) {
      const replies: unknown[] = [];
      const remote = new RemoteOperationInvoker({
        ...scripted([]),
        preflight: async (input, signal) => {
          const reply = await preflight(input, signal);
          replies.push(reply);
          return reply;
        },
      });
      const advice = remote.preflight(request(address));
      if (advice.status === "refused") throw new Error(label);
      const response = await advice.value;
      equal(
        response.kind === "error" && response.error.toText(),
        expected,
        label,
      );
      equal(
        replies,
        [{ kind: "error", text: preflight === served ? expected : text }],
        label,
      );
    }
    equal(calls, 1, label);
    equal(starts, 0, label);
  }
});

test("delegate: an unnamed first error of any code ends before selection; a first success, value or closure must name one", async () => {
  // Each of these follows a selection, which the first frame must name.
  const implied = [
    '{"kind":"complete"}',
    '{"kind":"output","value":1}',
    '{"kind":"input_closed"}',
  ];
  for (const frame of implied) {
    const { events, finding } = await remoteRun([frame]);
    equal(events, ["error:ERR_FRAME_PROTOCOL"], frame);
    equal(finding, "frame-protocol", `${frame} evidence`);
  }
  // An invocation that ends before a binding is selected names none (operation-invoker-0.1).
  // There is no whitelist: refusals, valid challenges and application codes are relayed exactly,
  // and the absent name is not read as a selection.
  const preselection: [string, string][] = [
    ['{"code":"ERR_OPERATION_NOT_FOUND"}', "error:ERR_OPERATION_NOT_FOUND"],
    ['{"code":"ERR_BINDING_NOT_FOUND"}', "error:ERR_BINDING_NOT_FOUND"],
    ['{"code":"ERR_CANCELLED"}', "error:ERR_CANCELLED"],
    ['{"code":"ERR_TRANSPORT_CLOSED"}', "error:ERR_TRANSPORT_CLOSED"],
    ['{"code":"ERR_FRAME_PROTOCOL"}', "error:ERR_FRAME_PROTOCOL"],
    ['{"code":"ERR_EXECUTION_FAILED"}', "error:ERR_EXECUTION_FAILED"],
    ['{"code":"ERR_REFUSED"}', "error:ERR_REFUSED"],
    [
      '{"code":"ERR_REFUSED","data":{"reason":"quota"}}',
      'error:ERR_REFUSED:{"reason":"quota"}',
    ],
    [
      `{"code":"CONTEXT_REQUIRED","data":${CHALLENGE_TEXT}}`,
      `error:CONTEXT_REQUIRED:${CHALLENGE_TEXT}`,
    ],
    ['{"code":"app.failed"}', "error:app.failed"],
    ['{"code":"app.failed","data":null}', "error:app.failed:null"],
  ];
  for (const [error, expected] of preselection) {
    // A missing operation must be asked for by an unresolved name.
    const addresses =
      expected === "error:ERR_OPERATION_NOT_FOUND"
        ? [op("missing"), op("missing", ["echo.b"])]
        : [op("echo"), op("pair")];
    for (const address of addresses) {
      const { events, finding } = await remoteRun(
        [`{"kind":"error","error":${error}}`],
        address,
      );
      equal(events, [expected], `${error}: relayed, naming nothing`);
      equal(finding, undefined, `${error}: no local finding`);
    }
  }
  // A malformed challenge is still a frame violation, named or not.
  for (const error of [
    '{"code":"CONTEXT_REQUIRED"}',
    '{"code":"CONTEXT_REQUIRED","data":null}',
    '{"code":"CONTEXT_REQUIRED","data":{"message":"","schema":{}}}',
    '{"code":"CONTEXT_REQUIRED","data":{"message":"m"}}',
  ]) {
    for (const frame of [
      `{"kind":"error","error":${error}}`,
      `{"kind":"error","binding":"echo.b","error":${error}}`,
    ]) {
      const { events, finding } = await remoteRun([frame]);
      equal(events, ["error:ERR_FRAME_PROTOCOL"], frame);
      equal(finding, "frame-protocol", `${frame} evidence`);
    }
  }
  // A named error is held to the request and to the first frame like any other.
  const misnamed: [readonly string[], string[]][] = [
    [
      ['{"kind":"error","binding":"null.b","error":{"code":"ERR_REFUSED"}}'],
      ["error:ERR_FRAME_PROTOCOL"],
    ],
    [
      ['{"kind":"error","binding":"nope","error":{"code":"app.failed"}}'],
      ["error:ERR_FRAME_PROTOCOL"],
    ],
    [
      [
        OUT1,
        '{"kind":"error","binding":"echo.b","error":{"code":"ERR_REFUSED"}}',
      ],
      ["binding:echo.b", "output:1", "error:ERR_FRAME_PROTOCOL"],
    ],
  ];
  for (const [frames, expected] of misnamed) {
    const { events, finding } = await remoteRun(frames);
    equal(events, expected, frames.join(" "));
    equal(finding, "frame-protocol", `${frames.join(" ")} evidence`);
  }
  const candidates = '{"candidates":["pair.a","pair.b"]}';
  const ambiguous = await remoteRun(
    [
      `{"kind":"error","error":{"code":"ERR_BINDING_SELECTION_REQUIRED","data":${candidates}}}`,
    ],
    op("pair"),
  );
  equal(
    ambiguous.events,
    [`error:ERR_BINDING_SELECTION_REQUIRED:${candidates}`],
    "candidates relayed exactly",
  );
  const named = await remoteRun([
    '{"kind":"error","binding":"echo.b","error":{"code":"ERR_REFUSED"}}',
  ]);
  equal(
    named.events,
    ["binding:echo.b", "error:ERR_REFUSED"],
    "a named refusal is relayed",
  );
});

test("a binding cannot be named after the attempt settles", async () => {
  let late: boolean | undefined;
  const call = Invocation.create(
    admittedLimits(),
    undefined,
    async (_io, signal, scope) => {
      await new Promise<void>((resolve) =>
        signal.addEventListener("abort", () => resolve(), { once: true }),
      );
      late = scope.selectBinding("echo.b");
      return COMPLETE;
    },
  );
  // Start the provider without reading a frame, then settle before any frame is read.
  const abort = new AbortController();
  const reading = call.output.next({ signal: abort.signal });
  await tick();
  abort.abort(new Error("stop waiting"));
  await rejects(reading, "the aborted read rejects");
  call.control.cancel();
  await ticks(2);
  equal(late, false, "refused after settlement");
  const frame = await call.output.next();
  equal(
    frame === undefined
      ? undefined
      : [frame.binding ?? null, describe(frame.event)],
    [null, "error:ERR_CANCELLED"],
    "the terminal names nothing",
  );
  equal(
    call.control.boundaryFailure(),
    undefined,
    "no evidence recorded after the terminal",
  );
});

test("delegate: nothing reaches a carrier after its release", async () => {
  const log: string[] = [];
  const connect: Connect = () => ({
    write: async (frame) => {
      log.push(`write:${(JSON.parse(frame) as { kind: string }).kind}`);
      return "accepted";
    },
    end: () => {
      log.push("end");
    },
    read: async () => {
      log.push("read");
      return '{"kind":"complete","binding":"echo.b"}';
    },
    abort: () => {
      log.push("abort");
    },
  });
  const call = invoke(
    new RemoteOperationInvoker({ connect }),
    request(op("echo")),
  );
  // Input stays open, so the settled attempt ends the input pump only after the release.
  equal(
    await transcript(call, [], false),
    ["binding:echo.b", "complete"],
    "transcript",
  );
  await ticks(3);
  equal(
    log,
    ["write:open", "read", "end", "abort"],
    "no close frame after the release",
  );
});

test("delegate: input evidence is fixed at settlement and counts a write still in flight", async () => {
  let accept: (result: "accepted" | "closed") => void = () => undefined;
  const carrier = stubCarrier(
    (i) => (i === 0 ? Promise.resolve(OUT1) : pending()),
    (frame) =>
      frame.startsWith('{"kind":"input"')
        ? new Promise<"accepted" | "closed">((resolve) => {
            accept = resolve;
          })
        : Promise.resolve("accepted" as const),
  );
  const call = invoke(
    new RemoteOperationInvoker({ connect: carrier.connect }),
    request(op("echo")),
  );
  equal((await call.output.next())?.event.kind, "output", "first frame");
  equal(await call.input.send(Json.of("2")), "accepted", "accepted locally");
  // This read drives the delegate: it receives "2" and the carrier holds the write.
  const reading = call.output.next();
  await ticks(2);
  call.control.cancel();
  const last = await reading;
  equal(
    last === undefined ? undefined : describe(last.event),
    "error:ERR_CANCELLED",
    "cancelled",
  );
  const evidence = call.control.diagnostic() as RemoteInputEvidence;
  assert(Object.isFrozen(evidence), "frozen at settlement");
  equal(
    [evidence.written, evidence.unwritten, call.control.undeliveredInputs()],
    [0, 1, 0],
    "the in-flight value is unwritten, not lost",
  );
  accept("accepted");
  await ticks(2);
  equal(
    [evidence.written, evidence.unwritten],
    [0, 1],
    "a late carrier acceptance changes nothing",
  );
});

test("only admitted Json and lifecycle values reach a frame", async () => {
  // An object posing as Json whose text would splice a binding member into a frame.
  const spoof = Object.create(Json.prototype, {
    text: { value: '1,"binding":"x"' },
    byteLength: { value: 1 },
  }) as Json;
  assert(!Json.is(spoof) && Json.is(Json.of("1")), "Json is brand-checked");
  assert(!("fromScanned" in Json), "no public unchecked constructor");
  assert(
    isBoundaryFailure(InvocationError.create("app.x", spoof)),
    "error data must be admitted",
  );
  assert(isBoundaryFailure(Context.parse(spoof)), "context must be admitted");
  const posingError = Object.create(InvocationError.prototype, {
    code: { value: "ERR_REFUSED" },
    data: { value: spoof },
  }) as InvocationError;
  assert(
    !InvocationError.is(posingError) &&
      Object.isFrozen(InvocationError.refused()),
    "errors are brand-checked and frozen",
  );

  const caller = Invocation.create(
    admittedLimits(),
    undefined,
    async () => COMPLETE,
  );
  assert(
    Object.isFrozen(caller) && Object.isFrozen(caller.output),
    "handles cannot be swapped",
  );
  equal(
    (
      (await rejects(
        caller.input.send(spoof),
        "caller input refuses a posing value",
      )) as { code?: string }
    ).code,
    "invalid-value",
    "code",
  );
  caller.output.abandon();

  const output = Invocation.create(admittedLimits(), undefined, async (io) => {
    await io.send(spoof);
    return COMPLETE;
  });
  equal(
    await transcript(output),
    ["error:ERR_EXECUTION_FAILED"],
    "provider output refused",
  );
  equal(
    output.control.boundaryFailure()?.kind,
    "invalid-value",
    "output evidence",
  );
  const posing = Invocation.create(admittedLimits(), undefined, async () =>
    errorOutcome(posingError),
  );
  equal(
    await transcript(posing),
    ["error:ERR_EXECUTION_FAILED"],
    "a posing error is no outcome",
  );
  equal(
    posing.control.boundaryFailure()?.kind,
    "invalid-outcome",
    "outcome evidence",
  );

  // A serving host relays only lifecycle invocations.
  const fake = {
    output: {
      next: async () => ({
        binding: undefined,
        event: { kind: "output", value: spoof },
      }),
      abandon: () => undefined,
    },
  };
  const posingInvoker: OperationInvoker = {
    invoke: () => ({
      status: "admitted",
      value: fake as unknown as Invocation,
    }),
    preflight: () => ({
      status: "refused",
      failure: { kind: "invalid-request", pointer: "" },
    }),
  };
  const stub = stubEnd((i) =>
    i === 0 ? Promise.resolve(openFrame("echo")) : pending(),
  );
  // Admission is configured, so the only defect left is the posing invocation.
  await serveOperationInvoker(posingInvoker, stub.end, HOST);
  equal(
    stub.written,
    ['{"kind":"error","error":{"code":"ERR_EXECUTION_FAILED"}}'],
    "no spliced frame",
  );

  // A delegate splices interface and context text only when they are admitted.
  const remote = new RemoteOperationInvoker(scripted([]));
  const badView = remote.invoke({
    interface: { ...VIEW, text: '{},"operation":"other"' },
    address: op("echo"),
    context: undefined,
  });
  equal(
    badView.status === "refused" ? badView.failure.pointer : badView.status,
    "/interface",
    "interface text must be one object",
  );
  const posingContext = Object.create(Context.prototype, {
    value: { value: spoof },
  }) as Context;
  const badContext = remote.invoke({
    interface: VIEW,
    address: op("echo"),
    context: posingContext,
  });
  equal(
    badContext.status === "refused"
      ? badContext.failure.pointer
      : badContext.status,
    "/context",
    "context must be parsed",
  );
});

test("a binding provider value that is not an Outcome is refused on its only read", async () => {
  // Invalid on the first read of `kind`. Handed back unrefused, the lifecycle's second read would
  // see a reserved code (relayed unchecked) or a completion (an invalid value turned into success).
  const later: [string, unknown, unknown][] = [
    ["reserved code", "error", InvocationError.of("ERR_OPERATION_NOT_FOUND")],
    ["completion", "complete", undefined],
  ];
  for (const [label, kind, error] of later) {
    const shifting = (): { value: object; reads: { kind: number } } => {
      const reads = { kind: 0 };
      const value = {
        get kind(): unknown {
          reads.kind++;
          return reads.kind === 1 ? "bogus" : kind;
        },
        error,
      };
      return { value, reads };
    };
    const direct = shifting();
    const provider: BindingInvoker = {
      handleInvoke: async () => direct.value as unknown as Outcome,
      handlePreflight: async () => ({ kind: "answer", challenge: null }),
    };
    const admission = invokeBinding(provider, {
      interface: VIEW,
      binding: "echo.b",
      context: undefined,
    });
    assert(admission.status === "admitted", "admitted");
    equal(
      await transcript(admission.value),
      ["error:ERR_EXECUTION_FAILED"],
      `${label}: binding call`,
    );
    equal(
      [admission.value.control.boundaryFailure()?.kind, direct.reads.kind],
      ["invalid-outcome", 1],
      `${label}: decided on one read`,
    );
    assert(
      admission.value.control.diagnostic() === direct.value,
      `${label}: kept as a local diagnostic`,
    );

    const routed = shifting();
    const invoker = new DefaultOperationInvoker({
      handleInvoke: async () => routed.value as unknown as Outcome,
      handlePreflight: async () => ({ kind: "answer", challenge: null }),
      canActOn: (candidate: string) => candidate === KIND,
    });
    const call = invoke(invoker, request(op("echo")));
    equal(
      await transcript(call),
      ["binding:echo.b", "error:ERR_EXECUTION_FAILED"],
      `${label}: operation call`,
    );
    equal(
      [call.control.boundaryFailure()?.kind, routed.reads.kind],
      ["invalid-outcome", 1],
      `${label}: operation call read once`,
    );
  }
});

test("Invocation.create reads its limits once and refuses invalid ones before any work", async () => {
  const valid = admittedLimits();
  let started = 0;
  const start: StartFn = async () => {
    started++;
    return COMPLETE;
  };
  const bad: [string, unknown][] = [
    ["zero input capacity", { ...valid, inputCapacity: 0 }],
    ["zero output capacity", { ...valid, outputCapacity: 0 }],
    ["NaN input capacity", { ...valid, inputCapacity: Number.NaN }],
    ["NaN output capacity", { ...valid, outputCapacity: Number.NaN }],
    ["NaN value policy", { ...valid, maxValueBytes: Number.NaN }],
    ["fractional capacity", { ...valid, outputCapacity: 1.5 }],
    [
      "infinite error budget",
      { ...valid, maxErrorBytes: Number.POSITIVE_INFINITY },
    ],
    ["error budget below 256", { ...valid, maxErrorBytes: 255 }],
    ["string capacity", { ...valid, inputCapacity: "1" }],
    [
      "missing member",
      { inputCapacity: 1, outputCapacity: 4, maxValueBytes: undefined },
    ],
    [
      "throwing getter",
      {
        ...valid,
        get outputCapacity(): number {
          throw new Error("synthetic getter failure");
        },
      },
    ],
    ["not an object", null],
  ];
  for (const [label, limits] of bad) {
    let thrown: unknown;
    try {
      Invocation.create(limits as InvocationLimits, undefined, start);
    } catch (error) {
      thrown = error;
    }
    assert(thrown instanceof TypeError, `${label}: refused`);
    equal(
      (thrown as { code?: string }).code,
      "invalid-limits",
      `${label}: code`,
    );
  }
  equal(started, 0, "no attempt exists, so nothing started");
  assert(
    isBoundaryFailure(invocationLimits({ outputCapacity: Number.NaN })),
    "admission refuses NaN too",
  );
  assert(
    isBoundaryFailure(
      invocationLimits({
        get inputCapacity(): number {
          throw new Error("synthetic getter failure");
        },
      }),
    ),
    "admission refuses a throwing getter instead of throwing",
  );

  // Each member is read once: later answers of 1000 and NaN neither widen the input queue nor stall output.
  const reads = { input: 0, output: 0 };
  const shifting = {
    get inputCapacity(): number {
      reads.input++;
      return reads.input === 1 ? 1 : 1000;
    },
    get outputCapacity(): number {
      reads.output++;
      return reads.output === 1 ? 4 : Number.NaN;
    },
    maxValueBytes: undefined,
    maxErrorBytes: 64 * 1024,
  };
  const call = Invocation.create(shifting, undefined, async (io) => {
    let n = 0;
    while ((await io.receive()) !== undefined) n++;
    await io.send(Json.of(String(n)));
    return COMPLETE;
  });
  equal(
    await call.input.send(Json.of("1")),
    "accepted",
    "fits the queue of one",
  );
  let second: string | undefined;
  const sending = call.input.send(Json.of("2")).then((result) => {
    second = result;
  });
  await ticks(2);
  equal(second, undefined, "the queue kept the capacity read at construction");
  const first = call.output.next();
  await sending;
  equal(second, "accepted", "accepted once the provider drained the queue");
  call.input.close();
  const frame = await first;
  equal(
    frame === undefined ? undefined : describe(frame.event),
    "output:2",
    "both values counted",
  );
  equal(await transcript(call, [], false), ["complete"], "completes");
  equal([reads.input, reads.output], [1, 1], "each member read once");
});

test("delegate: selection failures are refused on a named first frame and after any frame", async () => {
  const notFound = '{"code":"ERR_OPERATION_NOT_FOUND"}';
  const candidates = '{"candidates":["pair.a","pair.b"]}';
  const ambiguous = `{"code":"ERR_BINDING_SELECTION_REQUIRED","data":${candidates}}`;
  const closed = '{"kind":"input_closed","binding":"server.b"}';
  for (const error of [notFound, ambiguous]) {
    const cases: [string, readonly string[], OperationAddress, string[]][] = [
      // The name is consistent with the request, yet not adopted: the refused frame fixes no identity.
      [
        "named first frame",
        [`{"kind":"error","binding":"pair.a","error":${error}}`],
        op("pair"),
        ["error:ERR_FRAME_PROTOCOL"],
      ],
      [
        "named explicit binding",
        [`{"kind":"error","binding":"echo.b","error":${error}}`],
        bind("echo.b"),
        ["error:ERR_FRAME_PROTOCOL"],
      ],
      [
        "after an output",
        [OUT1, `{"kind":"error","error":${error}}`],
        op("echo"),
        ["binding:echo.b", "output:1", "error:ERR_FRAME_PROTOCOL"],
      ],
      [
        "after a closure",
        [closed, `{"kind":"error","error":${error}}`],
        op("server"),
        ["binding:server.b", "input-closed", "error:ERR_FRAME_PROTOCOL"],
      ],
    ];
    for (const [label, frames, address, expected] of cases) {
      const { events, finding } = await remoteRun(frames, address);
      equal(events, expected, `${error} ${label}`);
      equal(finding, "frame-protocol", `${error} ${label}: evidence`);
    }
  }
  const first = await remoteRun(
    [`{"kind":"error","error":${ambiguous}}`],
    op("pair"),
  );
  equal(
    first.events,
    [`error:ERR_BINDING_SELECTION_REQUIRED:${candidates}`],
    "an unnamed first frame is still relayed exactly",
  );
  equal(first.finding, undefined, "no local finding");
});

test("identity: a holder of an Invocation cannot name or rename its binding", async () => {
  const { invoker } = local();
  const missing = invoke(invoker, request(op("missing")));
  assert(!("withSelectedBinding" in missing), "no public identity setter");
  equal(
    await transcript(missing),
    ["error:ERR_OPERATION_NOT_FOUND"],
    "a selection failure names nothing",
  );

  // Naming at construction stays: it is how an operation invoker reports its own selection.
  const named = Invocation.create(
    admittedLimits(),
    undefined,
    async () => COMPLETE,
    "echo.b",
  );
  equal(
    await transcript(named),
    ["binding:echo.b", "complete"],
    "named at construction",
  );
  for (const key of ["", "\uD800"]) {
    const unnamed = Invocation.create(
      admittedLimits(),
      undefined,
      async () => COMPLETE,
      key,
    );
    equal(
      await transcript(unnamed),
      ["complete"],
      `${JSON.stringify(key)} is no binding key`,
    );
  }

  // A delegate's identity comes only from the remote's first frame.
  const remote = invoke(
    new RemoteOperationInvoker(
      scripted(['{"kind":"complete","binding":"echo.b"}']),
    ),
    request(op("echo")),
  );
  assert(
    !("withSelectedBinding" in remote),
    "no public identity setter on a delegated attempt",
  );
  equal(
    await transcript(remote),
    ["binding:echo.b", "complete"],
    "named by the remote",
  );
});

// ---- admission: limits, request snapshots and context on every invoker

const syntheticFailure = (): never => {
  throw new Error("synthetic getter failure");
};

/** One admission as `refused:<kind><pointer>`, `admitted` or `threw:<message>`. A throw is reported, never propagated. */
function admissionOf(run: () => Admission<unknown>): string {
  try {
    const admission = run();
    if (admission.status === "refused")
      return `refused:${admission.failure.kind}${admission.failure.pointer}`;
    // An admitted attempt is released unread; an admitted preflight just settles.
    if (Invocation.is(admission.value)) admission.value.output.abandon();
    return admission.status;
  } catch (error) {
    return `threw:${error instanceof Error ? error.message : String(error)}`;
  }
}

/** Every case whose admission does not start with its expectation, so one run reports all of them. */
function mismatches(
  cases: readonly (readonly [string, () => Admission<unknown>, string])[],
): string[] {
  return cases.flatMap(([label, run, expected]) => {
    const actual = admissionOf(run);
    return actual.startsWith(expected)
      ? []
      : [`${label}: ${actual} (expected ${expected})`];
  });
}

type AdmissionEntry = (
  context: PropertyDescriptor,
  options: unknown,
) => Admission<unknown>;

/**
 * Every admission entry point (operation and binding invoke and preflight, local and remote) over one
 * synthetic provider. `work` counts provider calls and carrier use, which no refusal may cause.
 */
function entryPoints(
  { view, address }: { view: unknown; address: OperationAddress } = {
    view: VIEW,
    address: op("echo"),
  },
): {
  entries: [string, AdmissionEntry][];
  work: () => number;
} {
  const kind = new FixtureKind();
  let work = 0;
  const provider: BindingInvoker & CanActOnKind = {
    canActOn: (candidate) => kind.canActOn(candidate),
    handleInvoke: (req, io, signal) => {
      work++;
      return kind.handleInvoke(req, io, signal);
    },
    handlePreflight: (req) => {
      work++;
      return kind.handlePreflight(req);
    },
  };
  const operations = new DefaultOperationInvoker(provider);
  const delegate = new RemoteOperationInvoker({
    connect: () => {
      work++;
      throw new Error("synthetic unused connect");
    },
    preflight: async () => {
      work++;
      return { kind: "lost" } as const;
    },
  });
  // The context member is defined by descriptor, so a case can make it a throwing getter.
  const operation = (context: PropertyDescriptor): OperationRequest =>
    Object.defineProperty({ interface: view, address }, "context", {
      enumerable: true,
      ...context,
    }) as OperationRequest;
  const binding = (context: PropertyDescriptor): BindingRequest =>
    Object.defineProperty({ interface: view, binding: "echo.b" }, "context", {
      enumerable: true,
      ...context,
    }) as BindingRequest;
  const entries: [string, AdmissionEntry][] = [
    [
      "local invoke",
      (context, options) =>
        operations.invoke(operation(context), options as InvokeOptions),
    ],
    [
      "local preflight",
      (context, options) =>
        operations.preflight(operation(context), options as InvokeOptions),
    ],
    [
      "remote invoke",
      (context, options) =>
        delegate.invoke(operation(context), options as InvokeOptions),
    ],
    [
      "remote preflight",
      (context, options) =>
        delegate.preflight(operation(context), options as InvokeOptions),
    ],
    [
      "binding invoke",
      (context, options) =>
        invokeBinding(provider, binding(context), options as InvokeOptions),
    ],
    [
      "binding preflight",
      (context, options) =>
        preflightBinding(provider, binding(context), options as InvokeOptions),
    ],
  ];
  return { entries, work: () => work };
}

/** A binding provider that reads its request only after a macrotask, as one awaiting I/O first would. */
function lateReader(): {
  provider: BindingInvoker & CanActOnKind;
  seen: string[];
} {
  const seen: string[] = [];
  const look = async (req: BindingRequest): Promise<void> => {
    await tick();
    seen.push(
      `${req.binding}:${req.context === undefined ? "no context" : "context"}`,
    );
  };
  const provider = {
    canActOn: (candidate: string) => candidate === KIND,
    handleInvoke: async (req: BindingRequest): Promise<Outcome> => {
      await look(req);
      return COMPLETE;
    },
    handlePreflight: async (req: BindingRequest): Promise<PreflightAnswer> => {
      await look(req);
      return { kind: "answer", challenge: null };
    },
  };
  return { provider, seen };
}

test("selection: the key checked is the key returned, including through getters", () => {
  const { invoker } = local();
  let explicit = 0;
  let ordered = 0;
  let item = 0;
  const keys = ["pair.a"];
  Object.defineProperty(keys, 0, {
    get: () => (++item === 1 ? "pair.a" : "null.b"),
  });
  const direct = invoker.select(
    request({
      kind: "binding",
      get binding() {
        return ++explicit === 1 ? "echo.b" : "null.b";
      },
    }),
  );
  const chosen = invoker.select(
    request({
      kind: "operation",
      name: "pair",
      get selection() {
        return ++ordered === 1 ? keys : ["null.b"];
      },
    }),
  );
  equal(
    [direct, chosen, explicit, ordered, item],
    [{ binding: "echo.b" }, { binding: "pair.a" }, 1, 1, 1],
    "read each key once",
  );
});

test("selection: capture the list before lookup and check the entire tail before support", () => {
  const keys = ["pair.a", "pair.b"];
  let queries = 0;
  const invoker = new DefaultOperationInvoker({
    ...lateReader().provider,
    canActOn() {
      queries++;
      return true;
    },
  });
  const chosen = invoker.select({
    ...request(op("pair", keys)),
    interface: {
      ...VIEW,
      operationIdentifiedBy(name) {
        keys.reverse();
        return VIEW.operationIdentifiedBy(name);
      },
    },
  });
  equal(chosen, { binding: "pair.a" }, "original order");
  for (const tail of ["null.b", "missing"]) {
    const error = invoker.select(request(op("pair", ["pair.a", tail])));
    assert(error instanceof InvocationError, "invalid tail");
    equal(error.code, "ERR_BINDING_NOT_FOUND", tail);
  }
  equal(queries, 1, "only the valid first call queried support");
});

test("selection and peer claims use whole kinds and the first listed sibling", async () => {
  const view = admitInterface(
    '{"openbindings":"0.2.0","operations":{"run":{}},"sources":{"a":{"kind":"X"},"b":{"kind":"Y"},"c":{"kind":"X"}},"bindings":{"u":{"operation":"run","source":"a"},"v":{"operation":"run","source":"b"},"w":{"operation":"run","source":"c"}}}',
  );
  assert(!isBoundaryFailure(view), "test view");
  const asked: string[] = [];
  const { provider, seen } = lateReader();
  let supported = "Y";
  const local = new DefaultOperationInvoker({
    ...provider,
    canActOn(kind) {
      const repeated = asked.includes(kind);
      asked.push(kind);
      return (kind === supported) !== repeated;
    },
  });
  const automatic = { interface: view, context: undefined, address: op("run") };
  const advisory = local.preflight(automatic);
  assert(advisory.status === "admitted", "preflight admitted");
  const answer = await advisory.value;
  assert(answer.kind === "answer" && answer.binding === "v", "only Y");
  equal(asked.splice(0), ["X", "Y"], "negative support reused");
  supported = "X";
  equal(
    await transcript(invoke(local, automatic)),
    ['error:ERR_BINDING_SELECTION_REQUIRED:{"candidates":["u","w"]}'],
    "positive support reused, preflight is separate",
  );
  equal(asked.splice(0), ["X", "Y"], "invocation asked again");
  equal(seen, ["v:no context"], "preflight alone reached a binding");

  for (const [address, binding, valid] of [
    [op("run"), "u", false],
    [op("run"), "v", true],
    [op("run", ["u", "v", "w"]), "w", false],
    [op("run", ["u", "u", "v"]), "v", true],
    [op("run", ["w", "w", "u"]), "w", true],
    [op("run", ["w", "missing"]), "w", false],
    [bind("w"), "w", true],
  ] as const) {
    const frame = JSON.stringify({ kind: "complete", binding });
    const call = invoke(new RemoteOperationInvoker(scripted([frame])), {
      interface: view,
      context: undefined,
      address,
    });
    equal(
      await transcript(call),
      valid ? ["binding:" + binding, "complete"] : ["error:ERR_FRAME_PROTOCOL"],
      frame,
    );
  }
  for (const [candidates, valid] of [
    [["w", "u"], true],
    [["v", "u", "w"], true],
    [["u", "v"], false],
    [["v", "w"], false],
  ] as const) {
    const code = "ERR_BINDING_SELECTION_REQUIRED";
    const data = { candidates };
    const frame = JSON.stringify({ kind: "error", error: { code, data } });
    const call = invoke(
      new RemoteOperationInvoker(scripted([frame])),
      automatic,
    );
    equal(
      await transcript(call),
      valid
        ? ["error:" + code + ":" + JSON.stringify(data)]
        : ["error:ERR_FRAME_PROTOCOL"],
      frame,
    );
  }
});

test("a gap in a custom view cannot hide a sibling from preflight", async () => {
  const source = admitInterface(`{
    "openbindings":"0.2.0","operations":{"run":{}},
    "sources":{"x":{"kind":"X"},"y":{"kind":"Y"}},
    "bindings":{
      "u":{"operation":"run","source":"x"},
      "v":{"operation":"run","source":"y"},
      "w":{"operation":"run","source":"x"}
    }
  }`);
  assert(!isBoundaryFailure(source), "test view");
  const rows = [...source.operationBindings("run")];
  rows[3] = rows[2];
  delete rows[2];
  const view: OperationRequest["interface"] = {
    text: source.text,
    binding: (key) => source.binding(key),
    operationIdentifiedBy: (name) => source.operationIdentifiedBy(name),
    operationBindings: () => rows,
  };
  const remote = new RemoteOperationInvoker({
    ...scripted([]),
    preflight: async () => ({
      kind: "error" as const,
      text: '{"code":"ERR_BINDING_SELECTION_REQUIRED","data":{"candidates":["u","v"]}}',
    }),
  });
  const result = remote.preflight({
    interface: view,
    context: undefined,
    address: op("run"),
  });
  assert(result.status === "admitted", "admitted");
  const reply = await result.value;
  equal(
    reply.kind === "error" && reply.error.code,
    "ERR_EXECUTION_FAILED",
    "the incomplete set cannot justify a choice",
  );
});

test("peer checks stop at the end of the addressed operation's bindings", async () => {
  const source = admitInterface(`{
    "openbindings":"0.2.0","operations":{"one":{},"two":{},"other":{}},
    "sources":{"s":{"kind":"X"}},
    "bindings":{
      "a":{"operation":"one","source":"s"},
      "b":{"operation":"two","source":"s"},
      "c":{"operation":"two","source":"s"},
      "d":{"operation":"other","source":"s"}
    }
  }`);
  assert(!isBoundaryFailure(source), "test view");
  const foreign = source.binding("d");
  assert(foreign !== undefined, "other operation's binding");
  let overreads = 0;
  const view: OperationRequest["interface"] = {
    text: source.text,
    binding: (key) => source.binding(key),
    operationIdentifiedBy: (name) => source.operationIdentifiedBy(name),
    operationBindings(operation) {
      const rows = [...source.operationBindings(operation)];
      // Only this array inherits a record outside its length. It is not
      // part of the operation, even though it has the same kind.
      const proto = Object.create(Array.prototype);
      Object.defineProperty(proto, rows.length, {
        get() {
          overreads++;
          return foreign;
        },
      });
      Object.setPrototypeOf(rows, Object.freeze(proto));
      return Object.freeze(rows);
    },
  };
  const observe = (name: string, frame: string) =>
    transcript(
      invoke(new RemoteOperationInvoker(scripted([frame])), {
        interface: view,
        context: undefined,
        address: op(name),
      }),
    );
  const complete = (binding: string) =>
    JSON.stringify({ kind: "complete", binding });
  const code = "ERR_BINDING_SELECTION_REQUIRED";
  const choice = (candidates: string[]) =>
    JSON.stringify({ kind: "error", error: { code, data: { candidates } } });
  equal(
    await observe("one", complete("a")),
    ["binding:a", "complete"],
    "the sole candidate is still possible",
  );
  equal(
    await observe("two", choice(["b", "c"])),
    ['error:ERR_BINDING_SELECTION_REQUIRED:{"candidates":["b","c"]}'],
    "both siblings account for the whole kind",
  );
  equal(
    await observe("two", complete("b")),
    ["error:ERR_FRAME_PROTOCOL"],
    "a real sibling prevents automatic selection",
  );
  equal(
    await observe("two", choice(["b", "d"])),
    ["error:ERR_FRAME_PROTOCOL"],
    "a foreign binding cannot substitute for the sibling",
  );
  equal(overreads, 0, "no record beyond the operation's bindings was read");
});

test("selection: a nested choice may reuse the caller's array without changing the outer choice", async () => {
  const view = admitInterface(`{
    "openbindings":"0.2.0","operations":{"one":{},"two":{}},
    "sources":{"x":{"kind":"X"},"y":{"kind":"Y"}},
    "bindings":{"a":{"operation":"one","source":"x"},
                "b":{"operation":"one","source":"y"},
                "c":{"operation":"two","source":"y"}}}`);
  assert(!isBoundaryFailure(view), "test view");
  const keys = ["a", "b"];
  const { provider, seen } = lateReader();
  const invoker = new DefaultOperationInvoker({
    ...provider,
    canActOn(kind) {
      if (kind === "Y") return true;
      keys.splice(0, keys.length, "c", "c");
      const inner = invoker.select({
        ...request(op("two", keys)),
        interface: view,
      });
      equal(inner, { binding: "c" }, "nested choice");
      return false;
    },
  });
  const outer = { ...request(op("one", keys)), interface: view };
  equal(invoker.select(outer), { binding: "b" }, "outer choice");
  keys.splice(0, keys.length, "a", "b");
  const advisory = invoker.preflight(outer);
  assert(advisory.status === "admitted", "preflight admitted");
  const answer = await advisory.value;
  assert(
    answer.kind === "answer" && answer.binding === "b",
    "preflight choice",
  );
  keys.splice(0, keys.length, "a", "b");
  const call = invoker.invoke(outer);
  assert(call.status === "admitted", "call admitted");
  equal((await call.value.output.next())?.binding, "b", "invocation choice");
  equal(
    seen,
    ["b:no context", "b:no context"],
    "only the selected provider calls",
  );
});

test("admission: throwing or null limits are refused, never thrown, by every invoker and before any work", () => {
  const throwingMember: Partial<InvocationLimits> = {
    get outputCapacity(): number {
      return syntheticFailure();
    },
  };
  const absent: PropertyDescriptor = { value: undefined };
  const { entries, work } = entryPoints();
  const perCall: [string, unknown, string][] = [
    [
      "a throwing limits member",
      { limits: throwingMember },
      "refused:invalid-limits",
    ],
    [
      "a throwing limits getter",
      {
        get limits(): unknown {
          return syntheticFailure();
        },
      },
      "refused:invalid-limits",
    ],
    // As invokeBinding already holds: null is not a Partial<InvocationLimits>, so it is not "no overrides".
    ["null limits", { limits: null }, "refused:invalid-limits"],
    // Not a limits question, so any refusal will do; a TypeError escaping admission will not.
    ["null options", null, "refused:"],
  ];
  equal(
    mismatches(
      entries.flatMap(([name, run]) =>
        perCall.map(
          ([label, options, expected]) =>
            [
              `${name}, ${label}`,
              () => run(absent, options),
              expected,
            ] as const,
        ),
      ),
    ),
    [],
    "per-call options",
  );

  const kind = new FixtureKind();
  const unused: Connect = () => syntheticFailure();
  const constructed: [string, OperationInvoker][] = [
    [
      "local, a throwing constructor limits member",
      new DefaultOperationInvoker(kind, throwingMember),
    ],
    [
      "local, null constructor limits",
      new DefaultOperationInvoker(
        kind,
        null as unknown as Partial<InvocationLimits>,
      ),
    ],
    [
      "remote, a throwing limits member",
      new RemoteOperationInvoker({ connect: unused, limits: throwingMember }),
    ],
    [
      "remote, a throwing limits getter",
      new RemoteOperationInvoker({
        connect: unused,
        get limits(): Partial<InvocationLimits> {
          return syntheticFailure();
        },
      }),
    ],
    [
      "remote, null limits",
      new RemoteOperationInvoker({
        connect: unused,
        limits: null as unknown as Partial<InvocationLimits>,
      }),
    ],
  ];
  equal(
    mismatches(
      constructed.flatMap(([label, invoker]) => [
        [
          `${label}: invoke`,
          () => invoker.invoke(request(op("echo"))),
          "refused:invalid-limits",
        ] as const,
        [
          `${label}: preflight`,
          () => invoker.preflight(request(op("echo"))),
          "refused:invalid-limits",
        ] as const,
      ]),
    ),
    [],
    "invoker-wide limits",
  );
  equal([work(), kind.calls], [0, 0], "no provider call and no carrier use");
});

test("admission: requests are read once at entry; later mutation or getter answers reach no provider", async () => {
  const parsed = Context.parse(Json.of(GRANTED_CONTEXT));
  assert(!isBoundaryFailure(parsed), "context");
  const granted: Context = parsed;

  // Binding calls, with the caller's request mutated after entry and before the provider reads it.
  const late = lateReader();
  const mutable = {
    interface: VIEW,
    binding: "echo.b",
    context: undefined as Context | undefined,
  };
  const invoked = invokeBinding(late.provider, mutable);
  const preflighted = preflightBinding(late.provider, mutable);
  assert(
    invoked.status === "admitted" && preflighted.status === "admitted",
    "admitted",
  );
  mutable.binding = "null.b";
  mutable.context = granted;
  equal(
    {
      invoke: await transcript(invoked.value),
      preflight: (await preflighted.value).kind,
      seen: late.seen,
    },
    {
      invoke: ["complete"],
      preflight: "answer",
      seen: ["echo.b:no context", "echo.b:no context"],
    },
    "binding calls: the provider sees the request as admitted",
  );

  // Binding calls, with getters that answer an admissible key once and an empty one (and a context) afterwards.
  const shifting = (): {
    req: BindingRequest;
    reads: { binding: number; context: number };
  } => {
    const reads = { binding: 0, context: 0 };
    const req = {
      interface: VIEW,
      get binding(): string {
        reads.binding++;
        return reads.binding === 1 ? "echo.b" : "";
      },
      get context(): Context | undefined {
        reads.context++;
        return reads.context === 1 ? undefined : granted;
      },
    };
    return { req, reads };
  };
  const once = lateReader();
  const invokeReads = shifting();
  const preflightReads = shifting();
  const invokedOnce = invokeBinding(once.provider, invokeReads.req);
  const preflightedOnce = preflightBinding(once.provider, preflightReads.req);
  assert(
    invokedOnce.status === "admitted" && preflightedOnce.status === "admitted",
    "admitted on the first answers",
  );
  equal(
    {
      invoke: await transcript(invokedOnce.value),
      preflight: (await preflightedOnce.value).kind,
      seen: once.seen,
      reads: [invokeReads.reads, preflightReads.reads].map((reads) => [
        reads.binding,
        reads.context,
      ]),
    },
    {
      invoke: ["complete"],
      preflight: "answer",
      seen: ["echo.b:no context", "echo.b:no context"],
      reads: [
        [1, 1],
        [1, 1],
      ],
    },
    "binding calls: each member read once, at entry",
  );

  // Operation invokers, local and remote: mutating the caller's request after entry changes neither
  // the selection, the context the provider sees, nor the open frame.
  const address = { kind: "operation" as const, name: "echo" };
  const operationRequest = {
    interface: VIEW,
    address,
    context: undefined as Context | undefined,
  };
  const routed = lateReader();
  const operations = new DefaultOperationInvoker(routed.provider);
  const localCall = invoke(operations, operationRequest);
  const localPreflight = operations.preflight(operationRequest);
  const script = scripted(['{"kind":"complete","binding":"echo.b"}']);
  const remoteCall = invoke(
    new RemoteOperationInvoker(script),
    operationRequest,
  );
  assert(localPreflight.status === "admitted", "local preflight admitted");
  address.name = "null";
  operationRequest.context = granted;
  const answered = await localPreflight.value;
  equal(
    {
      local: await transcript(localCall),
      localPreflight:
        answered.kind === "answer" ? answered.binding : answered.kind,
      seen: routed.seen,
      remote: await transcript(remoteCall),
      open: script.written[0],
    },
    {
      local: ["binding:echo.b", "complete"],
      localPreflight: "echo.b",
      seen: ["echo.b:no context", "echo.b:no context"],
      remote: ["binding:echo.b", "complete"],
      open: openFrame("echo"),
    },
    "operation invokers: the request as admitted",
  );
});

test("admission: a context that Context.parse did not make is refused at entry by every invoker", () => {
  const parsed = Context.parse(Json.of(GRANTED_CONTEXT));
  assert(!isBoundaryFailure(parsed), "context");
  const granted: Context = parsed;
  const posing = Object.create(Context.prototype, {
    value: { value: Json.of(GRANTED_CONTEXT) },
  }) as unknown;
  const malformed: [string, PropertyDescriptor, string][] = [
    [
      "a plain object holding Json",
      { value: { value: Json.of(GRANTED_CONTEXT) } },
      "refused:invalid-request/context",
    ],
    [
      "an object posing as a Context",
      { value: posing },
      "refused:invalid-request/context",
    ],
    [
      "context text",
      { value: GRANTED_CONTEXT },
      "refused:invalid-request/context",
    ],
    ["null", { value: null }, "refused:invalid-request/context"],
    ["a throwing getter", { get: syntheticFailure }, "refused:invalid-request"],
  ];
  const { entries, work } = entryPoints();
  equal(
    mismatches(
      entries.flatMap(([name, run]) =>
        malformed.map(
          ([label, context, expected]) =>
            [
              `${name}, ${label}`,
              () => run(context, undefined),
              expected,
            ] as const,
        ),
      ),
    ),
    [],
    "malformed context",
  );
  equal(work(), 0, "no provider call and no carrier use");
  // Control: the same entries admit a parsed context, so each refusal above is about the context alone.
  equal(
    mismatches(
      entries.map(
        ([name, run]) =>
          [
            `${name}, a parsed Context`,
            () => run({ value: granted }, undefined),
            "admitted",
          ] as const,
      ),
    ),
    [],
    "parsed context",
  );
});

test("admission: an interface without the functions a call reads is refused at entry by every invoker", async () => {
  const absent: PropertyDescriptor = { value: undefined };
  const throwing = Object.defineProperty({ ...VIEW }, "binding", {
    get: syntheticFailure,
  });
  const addresses: [string, OperationAddress][] = [
    ["by operation", op("echo")],
    ["by ordered selection", op("echo", ["echo.b"])],
    ["by binding", bind("echo.b")],
  ];
  const refusal = "refused:invalid-request/interface";
  for (const [label, view] of [
    ["undefined", undefined],
    ["null", null],
    ["an empty object", {}],
    ["text", "text"],
    ["only the document text", { text: VIEW.text }],
    ["no binding function", { ...VIEW, binding: undefined }],
    ["a throwing binding accessor", throwing],
  ] as const)
    for (const [how, address] of addresses) {
      const { entries, work } = entryPoints({ view, address });
      equal(
        mismatches(
          entries.map(
            ([name, enter]) =>
              [name, () => enter(absent, undefined), refusal] as const,
          ),
        ),
        [],
        `${label}, ${how}`,
      );
      equal(work(), 0, "no provider call and no carrier use");
    }
  // A call needs only what it reads: an explicit binding reads no operation,
  // and an ordered selection reads no candidate list.
  const { operationBindings: _list, ...listless } = VIEW;
  const { operationIdentifiedBy: _name, ...bindingsOnly } = listless;
  const partial: [unknown, OperationAddress, string][] = [
    [listless, op("echo"), refusal],
    [listless, op("echo", ["echo.b"]), "admitted"],
    [bindingsOnly, op("echo", ["echo.b"]), refusal],
    [bindingsOnly, bind("echo.b"), "admitted"],
  ];
  equal(
    mismatches(
      partial.flatMap(([view, address, expected], index) =>
        entryPoints({ view, address })
          .entries.filter(([name]) => !name.startsWith("binding"))
          .map(
            ([name, enter]) =>
              [
                `${name}, partial interface ${index}`,
                () => enter(absent, undefined),
                expected,
              ] as const,
          ),
      ),
    ),
    [],
    "partial interfaces",
  );
  // An attempt connects on its first read, so read whatever is admitted.
  let requests = 0;
  const remote = new RemoteOperationInvoker({
    connect: () => {
      requests++;
      throw new Error("synthetic lost connection");
    },
    preflight: async () => {
      requests++;
      return { kind: "lost" } as const;
    },
  });
  const send = async (view: unknown): Promise<number> => {
    requests = 0;
    const call = { ...request(op("echo")), interface: view as InterfaceView };
    const attempt = remote.invoke(call);
    if (attempt.status === "admitted") await attempt.value.output.next();
    const advice = remote.preflight(call);
    if (advice.status === "admitted") await advice.value;
    return requests;
  };
  equal(await send({ text: VIEW.text }), 0, "requests sent without functions");
  equal(await send(listless), 0, "requests sent without a candidate list");
  equal(await send(VIEW), 2, "control");
});

test("admission: a signal must be an AbortSignal, and invoker-wide limits are read once at construction", () => {
  const absent: PropertyDescriptor = { value: undefined };
  const { entries, work } = entryPoints();
  const signals: [string, unknown][] = [
    ["a signal-like object", { signal: { aborted: false } }],
    ["a null signal", { signal: null }],
    [
      "a throwing signal getter",
      {
        get signal(): unknown {
          return syntheticFailure();
        },
      },
    ],
  ];
  equal(
    mismatches(
      entries.flatMap(([name, run]) =>
        signals.map(
          ([label, options]) =>
            [
              `${name}, ${label}`,
              () => run(absent, options),
              "refused:invalid-request",
            ] as const,
        ),
      ),
    ),
    [],
    "signals",
  );
  equal(work(), 0, "no provider call and no carrier use");
  equal(
    mismatches(
      entries.map(
        ([name, run]) =>
          [
            `${name}, an AbortSignal`,
            () => run(absent, { signal: new AbortController().signal }),
            "admitted",
          ] as const,
      ),
    ),
    [],
    "control",
  );

  const limits: { outputCapacity?: number } = {};
  const operations = new DefaultOperationInvoker(new FixtureKind(), limits);
  const remote = new RemoteOperationInvoker({
    connect: () => syntheticFailure(),
    limits,
  });
  limits.outputCapacity = 0;
  equal(
    [operations, remote].map((invoker) =>
      admissionOf(() => invoker.invoke(request(op("echo")))),
    ),
    ["admitted", "admitted"],
    "a later change to invoker-wide limits changes no admission",
  );
});

test("serve reads its host configuration once per exchange and fails on one it cannot read", async () => {
  let reads = 0;
  const kind = new FixtureKind();
  const shifting = {
    ...HOST,
    get limits(): Partial<InvocationLimits> | undefined {
      reads++;
      return reads === 1 ? { maxValueBytes: 2 } : undefined;
    },
  };
  const hop = loopback((end) =>
    serveOperationInvoker(new DefaultOperationInvoker(kind), end, shifting),
  );
  const call = invoke(
    new RemoteOperationInvoker({ connect: hop.connect }),
    request(op("echo")),
  );
  equal(
    await transcript(call, ["123"]),
    ["binding:echo.b", "error:ERR_EXECUTION_FAILED"],
    "the first reading bounds the attempt",
  );
  equal([reads, kind.effects], [1, 0], "read once, nothing echoed");

  const broken = local();
  // Admission is configured, so the unreadable limits are the only fault.
  const throwing = {
    ...HOST,
    get limits(): Partial<InvocationLimits> {
      return syntheticFailure();
    },
  };
  const brokenHop = loopback((end) =>
    serveOperationInvoker(broken.invoker, end, throwing),
  );
  const failed = invoke(
    new RemoteOperationInvoker({ connect: brokenHop.connect }),
    request(op("echo")),
  );
  equal(
    await transcript(failed),
    ["error:ERR_EXECUTION_FAILED"],
    "the host's own failure, as a terminal; the serving call resolved",
  );
  equal(
    [failed.control.boundaryFailure()?.kind ?? "none", broken.kind.calls],
    ["none", 0],
    "relayed, not a local finding; no attempt started",
  );
});

test("serve: invalid host limits and local failures after a valid open are ERR_EXECUTION_FAILED; peer faults stay ERR_FRAME_PROTOCOL", async () => {
  const FAILED = '{"kind":"error","error":{"code":"ERR_EXECUTION_FAILED"}}';
  const PROTOCOL = '{"kind":"error","error":{"code":"ERR_FRAME_PROTOCOL"}}';
  let admits = 0;
  const counting = (text: string): ReturnType<typeof HOST.admit> => {
    admits++;
    return HOST.admit(text);
  };
  const serveOnce = async (
    invoker: OperationInvoker,
    options: Parameters<typeof serveOperationInvoker>[2],
    first = openFrame("echo"),
  ): Promise<string[]> => {
    const stub = stubEnd((i) => (i === 0 ? Promise.resolve(first) : pending()));
    await serveOperationInvoker(invoker, stub.end, options);
    assert(stub.state.ended, "output ended");
    return stub.written;
  };

  // Numeric zero included: each value is the host's own misconfiguration, checked before admission.
  const invalid: Partial<Record<keyof InvocationLimits, unknown>>[] = [
    { inputCapacity: 0 },
    { outputCapacity: 0 },
    { maxErrorBytes: 0 },
    { maxErrorBytes: 255 },
    { maxValueBytes: -1 },
    { maxValueBytes: 1.5 },
    { inputCapacity: "1" },
  ];
  for (const limits of invalid) {
    const { kind, invoker } = local();
    admits = 0;
    equal(
      await serveOnce(invoker, {
        admit: counting,
        limits: limits as Partial<InvocationLimits>,
      }),
      [FAILED],
      `${JSON.stringify(limits)}: the host's failure`,
    );
    equal([admits, kind.calls], [0, 0], `${JSON.stringify(limits)}: no work`);
  }

  // A valid zero value budget is a policy, not an absent one: it bounds the served attempt.
  const zero = new FixtureKind();
  const hop = loopback((end) =>
    serveOperationInvoker(new DefaultOperationInvoker(zero), end, {
      ...HOST,
      limits: { maxValueBytes: 0 },
    }),
  );
  equal(
    await transcript(
      invoke(
        new RemoteOperationInvoker({ connect: hop.connect }),
        request(op("echo")),
      ),
      ["1"],
    ),
    ["binding:echo.b", "error:ERR_EXECUTION_FAILED"],
    "zero bytes admits no value",
  );
  equal(zero.effects, 0, "nothing echoed");

  // An invoker refusal after a valid, admitted open is this host's, on both entry points.
  const refusal = {
    status: "refused",
    failure: { kind: "invalid-limits", pointer: "" },
  } as const;
  const refusing: OperationInvoker = {
    invoke: () => refusal,
    preflight: () => refusal,
  };
  equal(await serveOnce(refusing, HOST), [FAILED], "invoke refused");
  equal(
    await servePreflight(refusing, HOST)(
      `{"interface":${DOCUMENT_TEXT},"operation":"echo"}`,
      new AbortController().signal,
    ),
    { kind: "error", text: '{"code":"ERR_EXECUTION_FAILED"}' },
    "preflight refused",
  );

  // Frame faults and a refused document are still the peer's, even when the host is misconfigured.
  const misconfigured = { admit: counting, limits: { inputCapacity: 0 } };
  admits = 0;
  equal(
    await serveOnce(local().invoker, misconfigured, '{"kind":"bogus"}'),
    [PROTOCOL],
    "malformed open frame",
  );
  equal(
    await serveOnce(
      local().invoker,
      misconfigured,
      '{"kind":"input","value":1}',
    ),
    [PROTOCOL],
    "an open frame must come first",
  );
  equal(admits, 0, "no document admitted from a malformed frame");
  const refuseDocument = {
    admit: () => ({ kind: "invalid-request", pointer: "/interface" }) as const,
  };
  equal(
    await serveOnce(local().invoker, refuseDocument),
    [PROTOCOL],
    "a document admit refuses",
  );
  equal(
    await servePreflight(local().invoker, refuseDocument)(
      `{"interface":${DOCUMENT_TEXT},"operation":"echo"}`,
      new AbortController().signal,
    ),
    { kind: "error", text: '{"code":"ERR_FRAME_PROTOCOL"}' },
    "preflight: a document admit refuses",
  );
  equal(
    await servePreflight(local().invoker, HOST)(
      "not json",
      new AbortController().signal,
    ),
    { kind: "error", text: '{"code":"ERR_FRAME_PROTOCOL"}' },
    "preflight: malformed input",
  );
});

test("delegate: a rejected carrier read is transport loss; caller cancellation stays cancellation", async () => {
  // Loss: the read rejects while the attempt is live.
  const cause = new Error("synthetic read failure");
  const failing = stubCarrier((i) =>
    i === 0 ? Promise.resolve(OUT1) : Promise.reject(cause),
  );
  const lost = invoke(
    new RemoteOperationInvoker({ connect: failing.connect }),
    request(op("echo")),
  );
  equal(
    await transcript(lost),
    ["binding:echo.b", "output:1", "error:ERR_TRANSPORT_CLOSED"],
    "loss",
  );
  equal(
    lost.control.boundaryFailure()?.kind,
    "outer-transport-loss",
    "loss evidence",
  );
  assert(
    (lost.control.diagnostic() as RemoteInputEvidence).cause === cause,
    "cause kept",
  );

  // Cancellation: the caller cancels while a read is pending; that read rejects afterwards.
  const pendingRead: { reject?: (cause: unknown) => void } = {};
  const late = stubCarrier((i) =>
    i === 0
      ? Promise.resolve(OUT1)
      : new Promise<never>((_resolve, reject) => {
          pendingRead.reject = reject;
        }),
  );
  const call = invoke(
    new RemoteOperationInvoker({ connect: late.connect }),
    request(op("echo")),
  );
  const first = await call.output.next();
  equal(
    first === undefined ? undefined : describe(first.event),
    "output:1",
    "first frame",
  );
  await ticks(3);
  assert(pendingRead.reject !== undefined, "a second read is pending");
  call.control.cancel();
  pendingRead.reject(new Error("synthetic read failure after cancellation"));
  await ticks(3);
  equal(codeOf(call), "ERR_CANCELLED", "cancelled, not lost");
  equal(call.control.boundaryFailure(), undefined, "no loss recorded");
  equal(
    (call.control.diagnostic() as RemoteInputEvidence).cause,
    undefined,
    "the late rejection is no evidence",
  );
  equal(late.counts.aborts, 1, "carrier released once");
});

// ---- signals and host callbacks that throw

/**
 * One admission carried to its end: `refused:<kind><pointer>`, an attempt's last event and its evidence,
 * a preflight answer, or `threw`/`rejected` when something escaped. Nothing is propagated.
 */
async function settled(run: () => Admission<unknown>): Promise<string> {
  let admission: Admission<unknown>;
  try {
    admission = run();
  } catch {
    return "threw";
  }
  if (admission.status === "refused")
    return `refused:${admission.failure.kind}${admission.failure.pointer}`;
  const value = admission.value;
  if (Invocation.is(value)) {
    const events = await transcript(value);
    return `${events[events.length - 1]}/${value.control.boundaryFailure()?.kind ?? "none"}`;
  }
  try {
    // Operation and binding preflights share the error shape.
    const answer = (await value) as PreflightAnswer;
    return answer.kind === "error" ? `error:${answer.error.code}` : "answer";
  } catch {
    return "rejected";
  }
}

test("admission: a signal that only poses as an AbortSignal is refused, never thrown or rejected, before any work", async () => {
  const absent: PropertyDescriptor = { value: undefined };
  const { entries, work } = entryPoints();
  // Both pass `instanceof AbortSignal`; reading `aborted` throws on each, in every host.
  const signals: [string, () => unknown][] = [
    [
      "a signal made from AbortSignal.prototype",
      () => Object.create(AbortSignal.prototype),
    ],
    [
      "a signal whose aborted accessor throws",
      () =>
        Object.defineProperty(new AbortController().signal, "aborted", {
          get: syntheticFailure,
        }),
    ],
  ];
  const actual: string[] = [];
  for (const [name, run] of entries) {
    for (const [label, signal] of signals)
      actual.push(
        `${name}, ${label}: ${await settled(() => run(absent, { signal: signal() }))}`,
      );
  }
  equal(
    actual,
    entries.flatMap(([name]) =>
      signals.map(([label]) => `${name}, ${label}: refused:invalid-request`),
    ),
    "refused at admission",
  );
  equal(work(), 0, "no provider call and no carrier use");
});

test("signals: one that cannot be subscribed fails before any work; genuine ones still cancel and are released", async () => {
  const absent: PropertyDescriptor = { value: undefined };
  const { entries, work } = entryPoints();
  // Readable, so admitted; it throws only once an entry point subscribes to it.
  const unsubscribable = (): AbortSignal =>
    Object.defineProperty(new AbortController().signal, "addEventListener", {
      value: syntheticFailure,
    });
  const broken: string[] = [];
  for (const [name, run] of entries)
    broken.push(
      `${name}: ${await settled(() => run(absent, { signal: unsubscribable() }))}`,
    );
  equal(
    broken,
    entries.map(
      ([name]) =>
        `${name}: error:ERR_EXECUTION_FAILED${name.endsWith("invoke") ? "/invalid-request" : ""}`,
    ),
    "settled or answered, never thrown or rejected",
  );
  equal(work(), 0, "no provider call and no carrier use");

  const aborted = new AbortController();
  aborted.abort(new Error("synthetic withdrawal"));
  const cancelled: string[] = [];
  for (const [name, run] of entries)
    cancelled.push(
      `${name}: ${await settled(() => run(absent, { signal: aborted.signal }))}`,
    );
  equal(
    cancelled,
    entries.map(
      ([name]) =>
        `${name}: error:ERR_CANCELLED${name.endsWith("invoke") ? "/none" : ""}`,
    ),
    "an aborted signal cancels",
  );
  equal(work(), 0, "an aborted signal starts no work");

  // Every listener an entry point adds to a genuine signal is removed once its attempt or answer is over.
  const live = new Set<unknown>();
  let added = 0;
  const counted = (): AbortSignal => {
    const signal = new AbortController().signal;
    return Object.defineProperties(signal, {
      addEventListener: {
        value: (
          type: string,
          listener: EventListener,
          options?: AddEventListenerOptions,
        ) => {
          added++;
          live.add(listener);
          EventTarget.prototype.addEventListener.call(
            signal,
            type,
            listener,
            options,
          );
        },
      },
      removeEventListener: {
        value: (type: string, listener: EventListener) => {
          live.delete(listener);
          EventTarget.prototype.removeEventListener.call(
            signal,
            type,
            listener,
          );
        },
      },
    });
  };
  const done: string[] = [];
  for (const [name, run] of entries)
    done.push(
      `${name}: ${await settled(() => run(absent, { signal: counted() }))}`,
    );
  equal(
    done.filter(
      (line) => line.endsWith(": threw") || line.endsWith(": rejected"),
    ),
    [],
    "nothing escaped",
  );
  equal(
    [added, live.size],
    [entries.length, 0],
    "one listener per call, none left behind",
  );
});

test("signals: a preflight abort whose reason getter throws still cancels, locally and remotely", async () => {
  // The provider and carrier ignore their signal, so only the preflight's own abort listener can end the wait.
  const seen: AbortSignal[] = [];
  const park = (signal: AbortSignal): Promise<never> => {
    seen.push(signal);
    return pending();
  };
  const invokers: [string, OperationInvoker][] = [
    [
      "local",
      new DefaultOperationInvoker({
        canActOn: (candidate: string) => candidate === KIND,
        handleInvoke: async () => COMPLETE,
        handlePreflight: (_req, signal) => park(signal),
      }),
    ],
    [
      "remote",
      new RemoteOperationInvoker({
        connect: () => syntheticFailure(),
        preflight: (_input, signal) => park(signal),
      }),
    ],
  ];
  const withdrawal = new Error("synthetic withdrawal");
  const actual: string[] = [];
  for (const [name, invoker] of invokers) {
    for (const [label, throwing] of [
      ["an ordinary reason", false],
      ["a throwing reason getter", true],
    ] as const) {
      const controller = new AbortController();
      if (throwing)
        Object.defineProperty(controller.signal, "reason", {
          get: syntheticFailure,
        });
      const admission = invoker.preflight(request(op("echo")), {
        signal: controller.signal,
      });
      assert(admission.status === "admitted", `${name}, ${label}: admitted`);
      await tick();
      controller.abort(withdrawal);
      const answer = await admission.value;
      const reason: unknown = seen[seen.length - 1]?.reason;
      const forwarded =
        reason === withdrawal
          ? "forwarded"
          : reason instanceof DOMException && reason.name === "AbortError"
            ? "default"
            : "other";
      actual.push(
        `${name}, ${label}: ${answer.kind === "error" ? answer.error.code : answer.kind}, ${forwarded}`,
      );
    }
  }
  equal(
    actual,
    invokers.flatMap(([name]) => [
      `${name}, an ordinary reason: ERR_CANCELLED, forwarded`,
      `${name}, a throwing reason getter: ERR_CANCELLED, default`,
    ]),
    "cancelled, never stranded; the caller's reason is forwarded only when it can be read",
  );
});

test("serve: a preflight answer must be possible for the admitted request", async () => {
  const challenge = ContextChallenge.parse(Json.of(CHALLENGE_TEXT));
  if (isBoundaryFailure(challenge)) throw new Error("challenge fixture");
  const required = InvocationError.challenge(challenge);
  const selection = InvocationError.of("ERR_OPERATION_NOT_FOUND");
  const failed = { kind: "error", text: '{"code":"ERR_EXECUTION_FAILED"}' };
  let admissions = 0;
  for (const [operation, report, expected] of [
    [
      "missing",
      { kind: "error", error: selection },
      { kind: "error", text: selection.toText() },
    ],
    ["repeat", { kind: "error", error: required }, failed],
    ["repeat", { kind: "answer", binding: "null.b", challenge }, failed],
    ["repeat", { kind: "answer", binding: "missing", challenge: null }, failed],
    [
      "repeat",
      { kind: "answer", binding: "echo.b", challenge: null },
      { kind: "result", text: '{"binding":"echo.b","challenge":null}' },
    ],
  ] as const) {
    const invoker: OperationInvoker = {
      invoke: () => {
        throw new Error("unexpected invocation");
      },
      preflight: () => {
        admissions++;
        return { status: "admitted", value: Promise.resolve(report) };
      },
    };
    const reply = await servePreflight(invoker, HOST)(
      `{"interface":${DOCUMENT_TEXT},"operation":"${operation}"}`,
      new AbortController().signal,
    );
    equal(reply, expected, "wire answer");
  }
  equal(admissions, 5, "one attempt per request");
});

test("serve: later address edits cannot change which binding a prediction concerns", async () => {
  for (const replace of [false, true]) {
    const invoker: OperationInvoker = {
      invoke: () => {
        throw new Error("unexpected invocation");
      },
      preflight: (input) => ({
        status: "admitted",
        value: Promise.resolve().then(() => {
          if (replace) Object.assign(input, { address: bind("pair.b") });
          else if (input.address.kind === "operation") {
            Object.assign(input.address.selection!, { 0: "pair.b" });
          }
          return {
            kind: "answer",
            binding: "pair.b",
            challenge: null,
          } as const;
        }),
      }),
    };
    const reply = await servePreflight(invoker, HOST)(
      `{"interface":${DOCUMENT_TEXT},"operation":"pair","selection":["pair.a"]}`,
      new AbortController().signal,
    );
    equal(
      reply,
      { kind: "error", text: '{"code":"ERR_EXECUTION_FAILED"}' },
      "the original request only permits pair.a",
    );
  }
});

test("serve: an admit callback that throws is the host's ERR_EXECUTION_FAILED, and the serving call resolves", async () => {
  const { kind, invoker } = local();
  const admit = (): never => syntheticFailure();
  const stub = stubEnd((i) =>
    i === 0 ? Promise.resolve(openFrame("echo")) : pending(),
  );
  await serveOperationInvoker(invoker, stub.end, { admit });
  equal(
    stub.written,
    ['{"kind":"error","error":{"code":"ERR_EXECUTION_FAILED"}}'],
    "the host's own failure, without local details",
  );
  assert(stub.state.ended, "output ended");

  const reply = await servePreflight(invoker, { admit })(
    `{"interface":${DOCUMENT_TEXT},"operation":"echo"}`,
    new AbortController().signal,
  );
  equal(
    reply,
    { kind: "error", text: '{"code":"ERR_EXECUTION_FAILED"}' },
    "preflight: the host's failure, not a rejection read as a lost carrier",
  );
  equal(kind.calls, 0, "no attempt started");
});

// ---- exact JSON boundary: depth, envelopes, duplicates and whitespace

/** Arrays `levels` containers deep around one number. */
const nest = (levels: number): string =>
  "[".repeat(levels) + "0" + "]".repeat(levels);
/** An object `levels` containers deep, its root included. */
const nestObject = (levels: number): string => `{"x":${nest(levels - 1)}}`;

const inputOf = (text: string): string => {
  const frame = decodeInputFrame(text);
  if (isBoundaryFailure(frame)) return `refused:${frame.kind}${frame.pointer}`;
  switch (frame.kind) {
    case "input":
      return frame.value.text;
    case "open":
      return `${frame.input.interfaceText}|${frame.input.context?.value.text ?? "-"}`;
    default:
      return "close";
  }
};

const outputOf = (text: string): string => {
  const frame = decodeOutputFrame(text);
  return isBoundaryFailure(frame)
    ? `refused:${frame.kind}`
    : describe(frame.event);
};

test("scanner bounds nesting at the SDK's 10,000 levels, root included, without host recursion", () => {
  equal(MAX_DEPTH, 10_000, "the SDK's default maxDepth");
  equal(checkJson(nest(MAX_DEPTH), "none"), undefined, "10,000 arrays");
  equal(
    checkJson(`{"a":`.repeat(MAX_DEPTH) + "0" + "}".repeat(MAX_DEPTH), "all"),
    undefined,
    "10,000 objects",
  );
  equal(
    checkJson(nest(MAX_DEPTH + 1), "none"),
    { reason: "depth-limit", offset: MAX_DEPTH },
    "10,001 refused at its opening bracket",
  );
  equal(
    checkJson(
      `{"a":`.repeat(MAX_DEPTH + 1) + "0" + "}".repeat(MAX_DEPTH + 1),
      "none",
    )?.reason,
    "depth-limit",
    "10,001 objects",
  );
  // Far past any host stack: refused by count, never by a RangeError.
  equal(
    checkJson("[".repeat(1_000_000), "none")?.reason,
    "depth-limit",
    "a million open brackets",
  );
  equal(
    checkJson(`[${nest(MAX_DEPTH - 1)},{"s":${nest(MAX_DEPTH - 2)}}]`, "none"),
    undefined,
    "siblings do not add up",
  );
  equal(
    [checkJson('[1,"a"]', "none", 1), checkJson("[[1]]", "none", 1)?.reason],
    [undefined, "depth-limit"],
    "a smaller bound",
  );
  equal(
    checkJson(`[${"1,".repeat(100_000)}1]`, "none"),
    undefined,
    "width is not depth",
  );
});

test("scanner: an envelope's member values keep the whole bound; nothing else is an envelope", () => {
  const wrapped = objectMembers(
    `{"v":${nest(MAX_DEPTH)},"n":9007199254740993}`,
  );
  equal(
    isScanFailure(wrapped)
      ? wrapped.reason
      : [wrapped.get("v") === nest(MAX_DEPTH), wrapped.get("n")],
    [true, "9007199254740993"],
    "exact slices at 10,000",
  );
  equal(
    (objectMembers(`{"v":${nest(MAX_DEPTH + 1)}}`) as ScanFailure).reason,
    "depth-limit",
    "10,001 inside an envelope",
  );
  const twice = `{"e":{"d":${nest(MAX_DEPTH)}}}`;
  equal(
    isScanFailure(objectMembers(twice, "none", ["e"])),
    false,
    "a named member envelope",
  );
  equal(
    (objectMembers(twice) as ScanFailure).reason,
    "depth-limit",
    "an unnamed member is an ordinary value",
  );
  equal(
    (
      objectMembers(`{"e":{"d":${nest(MAX_DEPTH + 1)}}}`, "none", [
        "e",
      ]) as ScanFailure
    ).reason,
    "depth-limit",
    "10,001 two envelopes down",
  );
  equal(
    (objectMembers(`{"e":[${nest(MAX_DEPTH)}]}`, "none", ["e"]) as ScanFailure)
      .reason,
    "depth-limit",
    "an array is never an envelope",
  );
  equal(
    (
      objectMembers(`{"e":{"f":{"d":${nest(MAX_DEPTH)}}}}`, "none", [
        "e",
      ]) as ScanFailure
    ).reason,
    "depth-limit",
    "envelopes go one level down only",
  );
  equal(
    checkJson(`{"v":${nest(MAX_DEPTH)}}`, "none")?.reason,
    "depth-limit",
    "checkJson counts a whole value, wrapping included",
  );
  equal(
    (objectMembers('{"e":{"a":1,"a":2}}', "none", ["e"]) as ScanFailure).reason,
    "duplicate-member",
    "an envelope never repeats a name",
  );
  const ordinary = objectMembers('{"v":{"a":1,"a":2}}', "none", ["e"]);
  equal(
    isScanFailure(ordinary) ? ordinary.reason : ordinary.get("v"),
    '{"a":1,"a":2}',
    "an ordinary value keeps repeated names",
  );
});

test("outer JSON whitespace is not part of a value; other spaces are not JSON whitespace", () => {
  equal(
    Json.of(" \t\r\n[1 , 2]\n ").text,
    "[1 , 2]",
    "outer whitespace dropped, inner kept",
  );
  equal(
    [Json.of("\n9007199254740993\t").text, Json.of("\r\n{}").kind],
    ["9007199254740993", "object"],
    "numbers and kinds",
  );
  for (const space of [" ", "﻿", " ", "\u000b", "\u000c", "　"]) {
    for (const text of [
      `${space}1`,
      `1${space}`,
      `[1,${space}2]`,
      `{${space}"a":1}`,
    ]) {
      const refused = Json.parse(text);
      equal(
        Json.is(refused) ? "admitted" : refused.reason,
        "syntax",
        `U+${space.charCodeAt(0).toString(16)} in ${JSON.stringify(text)}`,
      );
    }
  }
  const members = objectMembers('\n{ "v" :\t{"a" : 1}\r\n, "s": "x" }\t');
  equal(
    isScanFailure(members)
      ? members.reason
      : [members.get("v"), members.get("s")],
    ['{"a" : 1}', '"x"'],
    "member slices exclude outer whitespace",
  );
  equal(
    outputOf(
      ' {"kind" : "output",\n"binding":"echo.b" ,"value" :\t[1, 2] \n} ',
    ),
    "output:[1, 2]",
    "a spaced output frame",
  );
  equal(
    inputOf(`{"kind":"input","value": 1}`),
    "refused:frame-protocol",
    "a frame with a non-JSON space",
  );
});

test("frames: wrapping spends no value depth, and 10,001 is refused in every slot", () => {
  const ok = nest(MAX_DEPTH);
  const deep = nest(MAX_DEPTH + 1);
  const iface = (levels: number): string =>
    `{"openbindings":"0.2.0","x":${nest(levels - 1)}}`;
  const input = (i: string, c: string): string =>
    `{"interface":${i},"operation":"echo","context":${c}}`;
  const open = (i: string, c: string): string =>
    `{"kind":"open","input":${input(i, c)}}`;

  equal(
    inputOf(`{"kind":"input","value":${ok}}`) === ok,
    true,
    "input value at 10,000",
  );
  equal(
    inputOf(`{"kind":"input","value":${deep}}`),
    "refused:frame-resource-limit",
    "input value at 10,001",
  );
  equal(
    inputOf(open(iface(MAX_DEPTH), nestObject(MAX_DEPTH))) ===
      `${iface(MAX_DEPTH)}|${nestObject(MAX_DEPTH)}`,
    true,
    "interface and context at 10,000, two envelopes down",
  );
  equal(
    inputOf(open(iface(MAX_DEPTH + 1), nestObject(MAX_DEPTH))),
    "refused:frame-resource-limit",
    "interface at 10,001",
  );
  equal(
    inputOf(open(iface(MAX_DEPTH), nestObject(MAX_DEPTH + 1))),
    "refused:frame-resource-limit",
    "context at 10,001",
  );
  equal(
    inputOf(
      `{"kind":"open","input":{"interface":${DOCUMENT_TEXT},"operation":"echo","selection":${ok}}}`,
    ),
    "refused:frame-protocol/input/selection",
    "a deep selection is refused unparsed",
  );
  // The unary preflight input: one envelope.
  equal(
    isBoundaryFailure(
      decodeOpenInput(input(iface(MAX_DEPTH), nestObject(MAX_DEPTH))),
    ),
    false,
    "preflight input at 10,000",
  );
  equal(
    isBoundaryFailure(
      decodeOpenInput(input(iface(MAX_DEPTH + 1), nestObject(MAX_DEPTH))),
    ),
    true,
    "preflight interface at 10,001",
  );
  equal(
    isBoundaryFailure(
      decodeOpenInput(input(iface(MAX_DEPTH), nestObject(MAX_DEPTH + 1))),
    ),
    true,
    "preflight context at 10,001",
  );

  equal(
    outputOf(`{"kind":"output","binding":"echo.b","value":${ok}}`) ===
      `output:${ok}`,
    true,
    "output value at 10,000",
  );
  equal(
    outputOf(`{"kind":"output","binding":"echo.b","value":${deep}}`),
    "refused:frame-resource-limit",
    "output value at 10,001",
  );
  equal(
    outputOf(
      `{"kind":"error","binding":"echo.b","error":{"code":"app.x","data":${ok}}}`,
    ) === `error:app.x:${ok}`,
    true,
    "error data at 10,000, two envelopes down",
  );
  equal(
    outputOf(
      `{"kind":"error","binding":"echo.b","error":{"code":"app.x","data":${deep}}}`,
    ),
    "refused:frame-resource-limit",
    "error data at 10,001",
  );
  const fromText = InvocationError.fromText(`{"code":"app.x","data":${ok}}`);
  equal(
    fromText instanceof InvocationError && fromText.data?.text === ok,
    true,
    "error text at 10,000",
  );
  equal(
    isBoundaryFailure(
      InvocationError.fromText(`{"code":"app.x","data":${deep}}`),
    ),
    true,
    "error text at 10,001",
  );
  const preflight = decodePreflightResult(
    `{"binding":"echo.b","challenge":${nestObject(MAX_DEPTH)}}`,
  );
  equal(
    isBoundaryFailure(preflight)
      ? preflight.kind
      : preflight.challenge?.text === nestObject(MAX_DEPTH),
    true,
    "challenge at 10,000",
  );
  equal(
    isBoundaryFailure(
      decodePreflightResult(
        `{"binding":"echo.b","challenge":${nestObject(MAX_DEPTH + 1)}}`,
      ),
    ),
    true,
    "challenge at 10,001",
  );
  equal(
    isBoundaryFailure(Context.parse(Json.of(nestObject(MAX_DEPTH)))),
    false,
    "a context at 10,000",
  );
});

test("frames: protocol and context objects refuse repeated names; ordinary values keep them exactly", () => {
  const repeated = '{"a":1,"a":{"b":2,"b":3}}';
  equal(
    inputOf(`{"kind":"input","value":${repeated}}`),
    repeated,
    "an input value",
  );
  equal(
    outputOf(`{"kind":"output","binding":"echo.b","value":${repeated}}`),
    `output:${repeated}`,
    "an output value",
  );
  equal(
    outputOf(
      `{"kind":"error","binding":"echo.b","error":{"code":"app.x","data":${repeated}}}`,
    ),
    `error:app.x:${repeated}`,
    "error data",
  );
  const refusals: [string, string][] = [
    [
      "open input",
      `{"kind":"open","input":{"interface":${DOCUMENT_TEXT},"operation":"echo","operation":"echo"}}`,
    ],
    [
      "context",
      `{"kind":"open","input":{"interface":${DOCUMENT_TEXT},"operation":"echo","context":{"a":{"b":1,"b":2}}}}`,
    ],
  ];
  for (const [label, frame] of refusals)
    assert(inputOf(frame).startsWith("refused:"), label);
  equal(
    outputOf(
      '{"kind":"error","binding":"echo.b","error":{"code":"x","code":"y"}}',
    ),
    "refused:frame-protocol",
    "error object",
  );
  equal(
    outputOf(
      '{"kind":"output","binding":"echo.b","binding":"echo.b","value":1}',
    ),
    "refused:frame-protocol",
    "frame",
  );
  equal(
    isBoundaryFailure(
      decodePreflightResult(
        '{"binding":"echo.b","binding":"echo.b","challenge":null}',
      ),
    ),
    true,
    "preflight result",
  );
});

test("depth: a 10,000-level value crosses local and remote lanes exactly; 10,001 is refused on both", async () => {
  const ok = nest(MAX_DEPTH);
  const deep = nest(MAX_DEPTH + 1);
  const refused = Json.parse(deep);
  equal(
    Json.is(refused) ? "admitted" : refused.reason,
    "depth-limit",
    "local admission refuses 10,001",
  );
  equal(
    (Json.parse(nestObject(MAX_DEPTH + 1)) as ScanFailure).reason,
    "depth-limit",
    "nor is a 10,001-level context",
  );
  const echoed = ["binding:echo.b", `output:${ok}`, "complete"];
  equal(
    await transcript(invoke(local().invoker, request(op("echo"))), [ok]),
    echoed,
    "local echo",
  );
  // Through a serving host, an input frame and an output frame each wrap the value.
  const hop = loopback((end) =>
    serveOperationInvoker(local().invoker, end, HOST),
  );
  equal(
    await transcript(
      invoke(
        new RemoteOperationInvoker({ connect: hop.connect }),
        request(op("echo"), nestObject(MAX_DEPTH)),
      ),
      [ok],
    ),
    echoed,
    "remote echo with a 10,000-level context",
  );

  // This host stops at its own depth limit and cannot judge the remaining bytes.
  for (const frame of [
    `{"kind":"output","binding":"echo.b","value":${deep}}`,
    `{"kind":"error","binding":"echo.b","error":{"code":"app.x","data":${deep}}}`,
  ]) {
    equal(
      await remoteRun([frame]),
      {
        events: ["error:ERR_EXECUTION_FAILED"],
        finding: "frame-resource-limit",
        pointer: "",
      },
      "delegate refuses 10,001",
    );
  }
  const relayed = await remoteRun([
    `{"kind":"error","binding":"echo.b","error":{"code":"app.x","data":${ok}}}`,
  ]);
  equal(
    relayed.events[1] === `error:app.x:${ok}` && relayed.finding === undefined,
    true,
    "delegate relays 10,000-level error data",
  );
  const stub = stubEnd((i) =>
    i === 0
      ? Promise.resolve(openFrame("echo"))
      : i === 1
        ? Promise.resolve(`{"kind":"input","value":${deep}}`)
        : pending(),
  );
  await serveOperationInvoker(local().invoker, stub.end, HOST);
  equal(
    stub.written.length === 1 &&
      stub.written[0]?.endsWith('"error":{"code":"ERR_EXECUTION_FAILED"}}'),
    true,
    `serving host refuses 10,001: ${stub.written.join(" ")}`,
  );
  const deepOpen = stubEnd((i) =>
    i === 0
      ? Promise.resolve(
          `{"kind":"open","input":{"interface":${DOCUMENT_TEXT},"operation":"echo","context":${nestObject(MAX_DEPTH + 1)}}}`,
        )
      : pending(),
  );
  await serveOperationInvoker(local().invoker, deepOpen.end, HOST);
  equal(
    deepOpen.written,
    ['{"kind":"error","error":{"code":"ERR_EXECUTION_FAILED"}}'],
    "serving host refuses a 10,001-level context",
  );
  equal(
    await servePreflight(local().invoker, HOST)(
      `{"interface":${DOCUMENT_TEXT},"operation":"echo","context":${nestObject(MAX_DEPTH + 1)}}`,
      new AbortController().signal,
    ),
    { kind: "error", text: '{"code":"ERR_EXECUTION_FAILED"}' },
    "preflight declines the same over-depth context",
  );

  const prior = '{"kind":"output","binding":"echo.b","value":1}';
  for (const [token, reason, code] of [
    [deep, "frame-resource-limit", "ERR_EXECUTION_FAILED"],
    [deep + "\ud800", "frame-resource-limit", "ERR_EXECUTION_FAILED"],
    ['1,"v\\u0061lue":' + deep, "frame-protocol", "ERR_FRAME_PROTOCOL"],
    [`${deep}!`, "frame-resource-limit", "ERR_EXECUTION_FAILED"],
    [`[!${deep}]`, "frame-protocol", "ERR_FRAME_PROTOCOL"],
  ] as const) {
    equal(
      await remoteRun([prior, `{"kind":"output","value":${token}}`]),
      {
        events: ["binding:echo.b", "output:1", `error:${code}`],
        finding: reason,
        pointer: "",
      },
      "keep committed output and only report what the scanner could check",
    );
  }
});

test("delegate: interface text is spliced as its exact token, at the full depth", () => {
  const opened = (text: string): string => {
    const admission = new RemoteOperationInvoker(scripted([])).invoke({
      interface: { ...VIEW, text },
      address: op("echo"),
      context: undefined,
    });
    if (admission.status === "refused")
      return `refused:${admission.failure.kind}${admission.failure.pointer}`;
    admission.value.output.abandon();
    return "admitted";
  };
  equal(opened(` \n${DOCUMENT_TEXT}\t`), "admitted", "outer JSON whitespace");
  equal(
    opened(` ${DOCUMENT_TEXT}`),
    "refused:invalid-request/interface",
    "a non-JSON space",
  );
  const deepDocument = (levels: number): string =>
    `${DOCUMENT_TEXT.slice(0, -1)},"x-deep":${nest(levels - 1)}}`;
  equal(opened(deepDocument(MAX_DEPTH)), "admitted", "a 10,000-level document");
  equal(
    opened(deepDocument(MAX_DEPTH + 1)),
    "refused:frame-resource-limit/interface",
    "exceeding the local budget does not establish malformed JSON",
  );
});

test("delegate: the open frame carries the trimmed interface token", async () => {
  const script = scripted(['{"kind":"complete","binding":"echo.b"}']);
  const call = invoke(new RemoteOperationInvoker(script), {
    interface: { ...VIEW, text: ` \r\n${DOCUMENT_TEXT}\n` },
    address: op("echo"),
    context: undefined,
  });
  equal(await transcript(call), ["binding:echo.b", "complete"], "transcript");
  equal(script.written[0], openFrame("echo"), "no outer whitespace spliced");
});

// ---- regressions: per-wait carrier subscriptions (no reactions accumulate on a shared lifetime promise)

function deferred<T>(): {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (cause: unknown) => void;
} {
  let resolve: (value: T) => void = () => undefined;
  let reject: (cause: unknown) => void = () => undefined;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** Track the listeners added to a genuine signal. A once-listener removed by dispatch stays in `live`. */
function trackListeners(signal: AbortSignal): {
  live: Set<unknown>;
  added: () => number;
} {
  const live = new Set<unknown>();
  let added = 0;
  Object.defineProperties(signal, {
    addEventListener: {
      value: (
        type: string,
        listener: EventListener,
        options?: AddEventListenerOptions,
      ) => {
        added++;
        live.add(listener);
        EventTarget.prototype.addEventListener.call(
          signal,
          type,
          listener,
          options,
        );
      },
    },
    removeEventListener: {
      value: (type: string, listener: EventListener) => {
        live.delete(listener);
        EventTarget.prototype.removeEventListener.call(signal, type, listener);
      },
    },
  });
  return { live, added: () => added };
}

test("unlessAborted: each wait subscribes once and unsubscribes on every settlement path", async () => {
  const controller = new AbortController();
  const signal = controller.signal;
  const tracked = trackListeners(signal);
  for (let i = 0; i < 100; i++)
    equal(
      await unlessAborted(signal, "closed", async () => i),
      i,
      "resolved value",
    );
  equal(
    [tracked.added(), tracked.live.size],
    [100, 0],
    "one subscription per wait, each removed",
  );

  const cause = new Error("synthetic carrier failure");
  assert(
    (await rejects(
      unlessAborted(signal, "closed", () => Promise.reject(cause)),
      "async rejection",
    )) === cause,
    "an async rejection keeps its cause",
  );
  let thrown: Promise<unknown> | undefined;
  try {
    thrown = unlessAborted(signal, "closed", () => {
      throw cause;
    });
  } catch {
    thrown = undefined;
  }
  assert(thrown !== undefined, "a synchronous throw does not escape the call");
  assert(
    (await rejects(thrown, "sync throw")) === cause,
    "a synchronous throw rejects with its cause",
  );
  equal(tracked.live.size, 0, "rejections unsubscribe too");

  const late = deferred<string>();
  const lateFailure = deferred<string>();
  const waits = [
    unlessAborted(signal, "closed", () => late.promise),
    unlessAborted(signal, "closed", () => lateFailure.promise),
  ];
  equal(tracked.live.size, 2, "pending waits stay subscribed");
  controller.abort();
  equal(
    await Promise.all(waits),
    ["closed", "closed"],
    "the abort resolves pending waits with the fallback",
  );
  late.resolve("late");
  lateFailure.reject(new Error("synthetic late failure"));
  // A late rejection left unhandled would fail the host run here.
  await tick();
  equal(await waits[0], "closed", "a late settlement changes nothing");

  let started = 0;
  const after = await unlessAborted(signal, "closed", async () => {
    started++;
    return "value";
  });
  equal(
    [after, started, tracked.added()],
    ["closed", 0, 104],
    "after the abort nothing starts or subscribes",
  );

  const own = new AbortController();
  equal(
    await unlessAborted(own.signal, "closed", () => {
      own.abort();
      return pending();
    }),
    "closed",
    "an abort during start ends the wait",
  );
});

test("delegate: every carrier read and write unsubscribes from the exchange signal as it settles", async () => {
  const frames = 200;
  const inputs = 50;
  const done = deferred<string | undefined>();
  const written: string[] = [];
  let aborts = 0;
  let tracked: ReturnType<typeof trackListeners> | undefined;
  // Tracking starts inside the first carrier call, after that wait has subscribed.
  const seen = (signal: AbortSignal | undefined): void => {
    if (tracked === undefined && signal !== undefined)
      tracked = trackListeners(signal);
  };
  const connect: Connect = () => {
    let i = 0;
    return {
      write: async (frame, signal) => {
        seen(signal);
        written.push(frame);
        return "accepted";
      },
      end: () => undefined,
      read: (signal) => {
        seen(signal);
        const n = i++;
        if (n >= frames) return done.promise;
        return Promise.resolve(
          `{"kind":"output",${n === 0 ? '"binding":"echo.b",' : ""}"value":${n}}`,
        );
      },
      abort: () => {
        aborts++;
      },
    };
  };
  const call = invoke(
    new RemoteOperationInvoker({ connect }),
    request(op("echo")),
  );
  const sending = (async () => {
    for (const value of range(inputs)) {
      if ((await call.input.send(Json.of(value))) !== "accepted") return;
    }
    call.input.close();
  })();
  let outputs = 0;
  for (let n = 0; n < frames; n++) {
    if ((await call.output.next())?.event.kind === "output") outputs++;
  }
  equal(outputs, frames, "every output relayed");
  const last = call.output.next();
  await sending;
  for (let t = 0; t < 50 && written[written.length - 1] !== CLOSE_FRAME; t++)
    await tick();
  equal(
    written.length,
    1 + inputs + 1,
    "the open frame, every input and the half-close",
  );
  assert(tracked !== undefined, "the carrier saw the exchange signal");
  assert(
    tracked.added() >= frames + inputs,
    `each read and write subscribed (${tracked.added()})`,
  );
  equal(tracked.live.size, 1, "only the pending read is still subscribed");
  done.resolve('{"kind":"complete"}');
  equal((await last)?.event.kind, "complete", "terminal");
  equal(
    [tracked.live.size, aborts],
    [0, 1],
    "nothing left subscribed; released once",
  );
});

test("delegate: a synchronously throwing carrier is an outer loss with the cause kept", async () => {
  const cause = new Error("synthetic synchronous carrier failure");
  const cases: [string, ReturnType<typeof stubCarrier>, string[]][] = [
    [
      "read",
      stubCarrier((i) => {
        if (i === 0) return Promise.resolve(OUT1);
        throw cause;
      }),
      ["binding:echo.b", "output:1", "error:ERR_TRANSPORT_CLOSED"],
    ],
    [
      "open",
      stubCarrier(
        () => pending(),
        () => {
          throw cause;
        },
      ),
      ["error:ERR_TRANSPORT_CLOSED"],
    ],
  ];
  for (const [name, carrier, expected] of cases) {
    const call = invoke(
      new RemoteOperationInvoker({ connect: carrier.connect }),
      request(op("echo")),
    );
    equal(await transcript(call), expected, `${name}: prefix kept`);
    equal(
      call.control.boundaryFailure()?.kind,
      "outer-transport-loss",
      `${name}: evidence`,
    );
    assert(
      (call.control.diagnostic() as RemoteInputEvidence).cause === cause,
      `${name}: cause kept locally`,
    );
    equal(carrier.counts.aborts, 1, `${name}: carrier released`);
  }

  const input = stubCarrier(
    (i) => (i === 0 ? Promise.resolve(OUT1) : pending()),
    (frame) => {
      if (frame.startsWith('{"kind":"input"')) throw cause;
      return Promise.resolve<"accepted">("accepted");
    },
  );
  const call = invoke(
    new RemoteOperationInvoker({ connect: input.connect }),
    request(op("echo")),
  );
  equal((await call.output.next())?.event.kind, "output", "first frame");
  equal(await call.input.send(Json.of("2")), "accepted", "accepted locally");
  equal(
    describe((await call.output.next())?.event ?? COMPLETE),
    "error:ERR_TRANSPORT_CLOSED",
    "input: the pending read ended",
  );
  const evidence = call.control.diagnostic() as RemoteInputEvidence;
  assert(evidence.cause === cause, "input: cause kept locally");
  equal(
    [evidence.written, evidence.unwritten, input.counts.aborts],
    [0, 1, 1],
    "input: no made-up delivery; released once",
  );
});

test("delegate: a carrier read that settles after release changes nothing", async () => {
  for (const settle of ["resolve", "reject"] as const) {
    const late = deferred<string | undefined>();
    const carrier = stubCarrier((i) =>
      i === 0 ? Promise.resolve(OUT1) : late.promise,
    );
    const call = invoke(
      new RemoteOperationInvoker({ connect: carrier.connect }),
      request(op("echo")),
    );
    equal(
      (await call.output.next())?.event.kind,
      "output",
      `${settle}: first frame`,
    );
    const last = call.output.next();
    await tick();
    call.control.cancel();
    equal(
      describe((await last)?.event ?? COMPLETE),
      "error:ERR_CANCELLED",
      `${settle}: cancelled while the read ignored its signal`,
    );
    if (settle === "resolve") late.resolve('{"kind":"complete"}');
    else late.reject(new Error("synthetic late carrier failure"));
    // A late rejection left unhandled would fail the host run here.
    await ticks(2);
    equal(
      [codeOf(call), carrier.counts.aborts],
      ["ERR_CANCELLED", 1],
      `${settle}: outcome kept, released once`,
    );
    equal(
      (call.control.diagnostic() as RemoteInputEvidence).cause,
      undefined,
      `${settle}: no evidence after release`,
    );
  }
});

test("serve: a synchronously throwing end is transport loss, and settlements after the exchange are ignored", async () => {
  const cause = new Error("synthetic synchronous server carrier failure");
  const park = local();
  const reads = stubEnd((i) => {
    if (i === 0) return Promise.resolve(openFrame("park"));
    throw cause;
  });
  await serveOperationInvoker(park.invoker, reads.end, HOST);
  await ticks(3);
  equal(
    reads.written,
    [
      '{"kind":"error","binding":"park.b","error":{"code":"ERR_TRANSPORT_CLOSED"}}',
    ],
    "a throwing read is transport loss, like a rejected one, not cancellation",
  );
  equal(park.kind.live, 0, "provider released after a throwing read");

  const flood = local();
  const writes = stubEnd(
    (i) => (i === 0 ? Promise.resolve(openFrame("flood")) : pending()),
    (_frame, i) => {
      if (i >= 2) throw cause;
      return Promise.resolve<"accepted">("accepted");
    },
  );
  await serveOperationInvoker(flood.invoker, writes.end, HOST);
  await ticks(3);
  equal(writes.written.length, 3, "no write after the throwing one");
  equal(flood.kind.live, 0, "provider released after a throwing write");
  assert(writes.state.ended, "output ended after a throwing write");

  for (const settle of ["resolve", "reject"] as const) {
    const late = deferred<string | undefined>();
    const stub = stubEnd((i) =>
      i === 0 ? Promise.resolve(openFrame("null")) : late.promise,
    );
    await serveOperationInvoker(local().invoker, stub.end, HOST);
    const expected = [
      '{"kind":"output","binding":"null.b","value":null}',
      '{"kind":"complete"}',
    ];
    equal(stub.written, expected, `${settle}: served while a read was pending`);
    if (settle === "resolve") late.resolve('{"kind":"bogus"}');
    else late.reject(new Error("synthetic late read failure"));
    // A late rejection left unhandled would fail the host run here.
    await ticks(2);
    equal(
      stub.written,
      expected,
      `${settle}: nothing written after the exchange`,
    );
  }
});

test("a first read during an earlier abort listener observes the caller signal", async () => {
  const bounds = invocationLimits();
  assert(!isBoundaryFailure(bounds), "limits");
  for (const shared of [true, false]) {
    const parent = new AbortController();
    const source = shared ? parent : new AbortController();
    let starts = 0;
    let first: ReturnType<Invocation["output"]["next"]> | undefined;
    parent.signal.addEventListener("abort", () => {
      first = call.output.next();
    });
    const call = Invocation.create(
      bounds,
      source.signal,
      async () => {
        starts++;
        return COMPLETE;
      },
      "chosen",
    );
    equal(await call.input.send(Json.of("1")), "accepted", "queued");
    parent.abort();
    const frame = await first;
    assert(frame !== undefined, "earlier listener read a terminal");
    equal(frame.binding, "chosen", "selected binding");
    equal(starts, shared ? 0 : 1, "provider starts");
    equal(
      describe(frame.event),
      shared ? "error:ERR_CANCELLED" : "complete",
      "outcome",
    );
    equal(call.control.undeliveredInputs(), 1, "provider never took input");
    equal(await call.output.next(), undefined, "one terminal");
  }
});

test("a private abort notification survives another listener stopping propagation", async () => {
  if (typeof AbortSignal.any !== "function") return;
  const bounds = invocationLimits({ inputCapacity: 1 });
  assert(!isBoundaryFailure(bounds), "limits");
  const parent = new AbortController();
  parent.signal.addEventListener("abort", (e) => e.stopImmediatePropagation(), {
    once: true,
  });
  let starts = 0;
  let release!: () => void;
  const gate = new Promise<void>((resolve) => (release = resolve));
  const make = () =>
    Invocation.create(bounds, parent.signal, async () => {
      starts++;
      await gate;
      return COMPLETE;
    });
  const active = make();
  const queued = make();
  const read = active.output.next();
  equal(await queued.input.send(Json.of("1")), "accepted", "first value");
  const waiting = queued.input.send(Json.of("2"));
  parent.abort();
  release();
  await ticks(2);
  equal(codeOf(queued), "ERR_CANCELLED", "unstarted call cancelled");
  equal(await waiting, "closed", "full input released");
  equal(queued.control.undeliveredInputs(), 1, "one accepted input");
  equal((await read)?.event.kind, "error", "started call stopped");
  equal(codeOf(active), "ERR_CANCELLED", "active call cancelled");
  equal(starts, 1, "no second start");
});

test("aborting a blocked read or send releases only that waiter even if a listener stops propagation", async () => {
  if (typeof AbortSignal.any !== "function") return;
  const bounds = invocationLimits({ inputCapacity: 1 });
  assert(!isBoundaryFailure(bounds), "limits");
  for (const reading of [false, true]) {
    const abort = new AbortController();
    abort.signal.addEventListener(
      "abort",
      (e) => e.stopImmediatePropagation(),
      { once: true },
    );
    let release!: () => void;
    const gate = new Promise<void>((resolve) => (release = resolve));
    const call = Invocation.create(bounds, undefined, async () => {
      await gate;
      return COMPLETE;
    });
    equal(await call.input.send(Json.of("1")), "accepted", "queued");
    const options = { signal: abort.signal };
    const reason = new Error("withdraw");
    const pending = reading
      ? call.output.next(options)
      : call.input.send(Json.of("2"), options);
    let rejected = false;
    const observed = pending.catch((err: unknown) => {
      rejected = err === reason;
    });
    await tick();
    abort.abort(reason);
    await tick();
    const before = rejected;
    release();
    // Drain even a broken pending send. Otherwise the lazy provider
    // cannot reach its terminal and the regression could hang this test.
    const end = reading ? undefined : call.output.next();
    await observed;
    assert(before, "withdrawal before provider release");
    equal(
      (await (end ?? call.output.next()))?.event.kind,
      "complete",
      "call can finish",
    );
    equal(call.control.undeliveredInputs(), 1, "only first accepted");
  }
});

test("withdrawal during preflight subscription never enters the provider or carrier", async () => {
  for (const after of [false, true]) {
    let starts = 0;
    const unexpected = (): never => {
      starts++;
      return syntheticFailure();
    };
    const invokers: OperationInvoker[] = [
      new DefaultOperationInvoker({
        canActOn: (kind) => kind === KIND,
        handleInvoke: unexpected,
        handlePreflight: unexpected,
      }),
      new RemoteOperationInvoker({
        connect: unexpected,
        preflight: unexpected,
      }),
    ];
    for (const invoker of invokers) {
      const controller = new AbortController();
      const signal = controller.signal;
      const add = signal.addEventListener.bind(signal);
      Object.defineProperty(signal, "addEventListener", {
        value: (
          type: string,
          handler: EventListener,
          options?: AddEventListenerOptions,
        ) => {
          if (!after) controller.abort();
          add(type, handler, options);
          if (after) controller.abort();
        },
      });
      const result = invoker.preflight(request(op("echo")), { signal });
      assert(result.status === "admitted", "admitted");
      const answer = await result.value;
      equal(starts, 0, "starts during cancellation");
      equal(
        answer.kind === "error" ? answer.error.code : answer.kind,
        "ERR_CANCELLED",
        "caller outcome",
      );
    }
  }
});

test("preflight cancellation during callback precedes an immediate reply or failure", async () => {
  for (const mode of ["throw", "reject", "reply"]) {
    for (const remote of [false, true]) {
      const controller = new AbortController();
      let starts = 0;
      const withdraw = <T>(reply: T): Promise<T> => {
        starts++;
        controller.abort();
        if (mode === "throw") return syntheticFailure();
        if (mode === "reject") return Promise.reject(new Error("late failure"));
        return Promise.resolve(reply);
      };
      const invoker: OperationInvoker = remote
        ? new RemoteOperationInvoker({
            connect: syntheticFailure,
            preflight: () => withdraw({ kind: "lost" } as const),
          })
        : new DefaultOperationInvoker({
            canActOn: (kind) => kind === KIND,
            handleInvoke: syntheticFailure,
            handlePreflight: () =>
              withdraw({ kind: "answer", challenge: null } as const),
          });
      const result = invoker.preflight(request(op("echo")), {
        signal: controller.signal,
      });
      assert(result.status === "admitted", "admitted");
      const answer = await result.value;
      equal(starts, 1, "one callback");
      equal(
        answer.kind === "error" ? answer.error.code : answer.kind,
        "ERR_CANCELLED",
        mode,
      );
    }
  }
});

test("preflight bounds a complete selection error and respects prior cancellation", async () => {
  const left = "a".repeat(93);
  const right = "b".repeat(93);
  const binding = { operation: "o", source: "s" };
  const view = admitInterface(
    JSON.stringify({
      openbindings: "0.2.0",
      operations: { o: {} },
      sources: { s: { kind: KIND } },
      bindings: { [left]: binding, [right]: binding },
    }),
  );
  assert(!isBoundaryFailure(view), "admitted interface");
  for (const [maxErrorBytes, abort, expected] of [
    [257, false, "ERR_BINDING_SELECTION_REQUIRED"],
    [256, false, "ERR_EXECUTION_FAILED"],
    [256, true, "ERR_CANCELLED"],
    [257, true, "ERR_CANCELLED"],
  ] as const) {
    const { kind, invoker } = local({ maxErrorBytes });
    const owner = new AbortController();
    if (abort) owner.abort();
    const admission = invoker.preflight(
      { ...request(op("o")), interface: view },
      { signal: owner.signal },
    );
    assert(admission.status === "admitted", "admitted preflight");
    const result = await admission.value;
    assert(result.kind === "error", "resolution error");
    equal(result.error.code, expected, "code");
    equal(
      result.error.data?.text,
      expected === "ERR_BINDING_SELECTION_REQUIRED"
        ? JSON.stringify({ candidates: [left, right] })
        : undefined,
      "all candidates or none",
    );
    equal(kind.calls, 0, "no invocation");
  }
});

test("challenge diagnostics identify the first invalid member after checking the envelope", () => {
  for (const [text, pointer] of [
    ['{"schema":null,"message":""}', "/message"],
    ['{"message":"why","schema":null}', "/schema"],
    ['{"message":"why"}', "/schema"],
    ['{"message":"why","message":"","schema":{}}', ""],
    ['{"message":"","schema":{},"extra":1}', ""],
  ] as const) {
    const result = ContextChallenge.parse(Json.of(text));
    assert(isBoundaryFailure(result), "invalid challenge");
    equal(result.pointer, pointer, "local pointer");
  }
  const text = '{"message":"why","schema":{"const":9007199254740993}}';
  const result = ContextChallenge.parse(Json.of(text));
  assert(!isBoundaryFailure(result), "preserved schema");
  equal(result.value.text, text, "no numeric conversion");
});

test("the resolution error constructors use the shared codes", () => {
  equal(
    InvocationError.operationNotFound().code,
    unresolved.Unknown,
    "operation",
  );
  equal(InvocationError.bindingNotFound().code, unresolved.Missing, "binding");
});

test("output and preflight agree on selected binding keys", () => {
  for (const binding of ["", "\ud800", null, 1, " ", "💬"]) {
    const output = decodeOutputFrame(
      JSON.stringify({ kind: "output", binding, value: null }),
    );
    const advice = decodePreflightResult(
      JSON.stringify({ binding, challenge: null }),
    );
    const accepted = binding === " " || binding === "💬";
    for (const answer of [output, advice]) {
      equal(!isBoundaryFailure(answer), accepted, "binding admission");
      if (!isBoundaryFailure(answer))
        equal(answer.binding, binding, "selected key");
    }
  }
});

test("frame members belong to the declared direction and event", () => {
  for (const text of [
    '{"kind":"close","value":null}',
    '{"kind":"input","value":null,"binding":"b"}',
    '{"kind":"output","value":null}',
  ]) {
    assert(isBoundaryFailure(decodeInputFrame(text)), "invalid input frame");
  }
  for (const text of [
    '{"kind":"output","value":null,"error":{}}',
    '{"kind":"input_closed","value":null}',
    '{"kind":"close"}',
  ]) {
    assert(isBoundaryFailure(decodeOutputFrame(text)), "invalid output frame");
  }
  assert(!isBoundaryFailure(decodeInputFrame('{"kind":"close"}')), "close");
  assert(
    !isBoundaryFailure(
      decodeOutputFrame('{"kind":"output","binding":"b","value":null}'),
    ),
    "output",
  );
});

test("a call cancelled during final binding lookup never enters its provider", async () => {
  for (const stop of ["caller", "control", "sibling"] as const) {
    const owner = new AbortController();
    const sibling = new AbortController();
    const kind = new FixtureKind();
    let call: Invocation | undefined;
    let observed: string | undefined;
    const view = {
      text: VIEW.text,
      operationBindings: (op: string) => VIEW.operationBindings(op),
      operationIdentifiedBy: (name: string) => VIEW.operationIdentifiedBy(name),
      binding(key: string) {
        const record = VIEW.binding(key);
        if (call !== undefined) {
          if (stop === "caller") owner.abort();
          else if (stop === "control") call.control.cancel();
          else sibling.abort();
          observed = codeOf(call);
        }
        return record;
      },
    };
    const admitted = invokeBinding(
      kind,
      { interface: view, binding: "echo.b", context: undefined },
      { signal: owner.signal },
    );
    assert(admitted.status === "admitted", "binding admitted");
    call = admitted.value;
    call.input.close();
    equal(kind.calls, 0, "lazy until first read");
    const terminal = await call.output.next();
    const active = stop === "sibling";
    equal(observed, active ? undefined : "ERR_CANCELLED", stop);
    equal(kind.calls, active ? 1 : 0, stop);
    equal(terminal?.event.kind, active ? "complete" : "error", stop);
    equal(codeOf(call), active ? "complete" : "ERR_CANCELLED", stop);
    equal(await call.output.next(), undefined, "one terminal");
  }
});

test("a cancelled provider lookup starts neither the call nor its preflight", async () => {
  for (const cancel of [true, false]) {
    for (const advisory of [true, false]) {
      const owner = new AbortController();
      let lookups = 0;
      let entries = 0;
      function read() {
        lookups++;
        if (cancel) owner.abort();
      }
      const provider: BindingInvoker = {
        get handleInvoke() {
          read();
          return async function (this: BindingInvoker) {
            assert(this === provider, "invocation receiver preserved");
            entries++;
            return COMPLETE;
          };
        },
        get handlePreflight() {
          read();
          return async function (this: BindingInvoker) {
            assert(this === provider, "preflight receiver preserved");
            entries++;
            return { kind: "answer" as const, challenge: null };
          };
        },
      };
      const binding = {
        interface: VIEW,
        binding: "echo.b",
        context: undefined,
      };
      const options = { signal: owner.signal };
      if (advisory) {
        const check = preflightBinding(provider, binding, options);
        assert(check.status === "admitted", "advice admitted");
        const answer = await check.value;
        equal(
          answer.kind === "error" ? answer.error.code : answer.kind,
          cancel ? "ERR_CANCELLED" : "answer",
          "advice",
        );
      } else {
        const opened = invokeBinding(provider, binding, options);
        assert(opened.status === "admitted", "call admitted");
        await opened.value.output.next();
        equal(
          codeOf(opened.value),
          cancel ? "ERR_CANCELLED" : "complete",
          "call",
        );
      }
      equal(
        [lookups, entries],
        [1, cancel ? 0 : 1],
        "one lookup, no late start",
      );
    }
  }
});

test("frame admission checks the envelope, then binding, then payload", () => {
  for (const [decode, kind, member, allowsBinding] of [
    [decodeInputFrame, "open", "input", false],
    [decodeInputFrame, "input", "value", false],
    [decodeOutputFrame, "output", "value", true],
    [decodeOutputFrame, "error", "error", true],
  ] as const) {
    for (const [fields, pointer] of [
      [{}, "/" + member],
      [{ binding: "" }, allowsBinding ? "/binding" : "/kind"],
      [{ binding: "", unexpected: 0 }, "/kind"],
    ] as const) {
      const text = JSON.stringify({ kind, ...fields });
      const result = decode(text);
      assert(isBoundaryFailure(result), text);
      equal(result.kind, "frame-protocol", text);
      equal(result.pointer, pointer, text);
    }
  }
});
