/** The same operation-contract scenarios, run on every lane with identical expectations. */
import { Json, type OperationAddress } from "./sdk.ts";
import { CHALLENGE_TEXT, GRANTED_CONTEXT } from "./data.ts";
import { assert, equal, rejects, test, ticks } from "./harness.ts";
import {
  bind,
  describe,
  invoke,
  LANES,
  op,
  range,
  request,
  transcript,
} from "./lanes.ts";

interface Scenario {
  readonly name: string;
  readonly address: OperationAddress;
  readonly inputs?: readonly string[];
  readonly context?: string;
  readonly expect: readonly string[];
}

const outputs = (values: readonly string[]): string[] =>
  values.map((v) => `output:${v}`);

const SCENARIOS: readonly Scenario[] = [
  {
    name: "zero outputs still name the binding on the terminal",
    address: op("empty"),
    expect: ["binding:empty.b", "complete"],
  },
  {
    name: "one null output",
    address: op("null"),
    expect: ["binding:null.b", "output:null", "complete"],
  },
  {
    name: "many inputs and outputs interleave",
    address: op("echo"),
    inputs: range(37),
    expect: ["binding:echo.b", ...outputs(range(37)), "complete"],
  },
  {
    name: "many inputs, one output",
    address: op("count"),
    inputs: range(37),
    expect: ["binding:count.b", "output:37", "complete"],
  },
  {
    name: "no inputs, many outputs after provider input closure",
    address: op("server"),
    expect: [
      "binding:server.b",
      "input-closed",
      ...outputs(range(23)),
      "complete",
    ],
  },
  {
    name: "concurrent duplex",
    address: op("duplex"),
    inputs: range(37),
    expect: ["binding:duplex.b", ...outputs(range(37)), "complete"],
  },
  {
    name: "exact value spellings survive every hop",
    address: op("echo"),
    inputs: [
      "9007199254740993",
      "1.0e+2",
      "-0",
      '"\\u00e9\\ud83d\\ude00"',
      '{"b":[],"a":1}',
    ],
    expect: [
      "binding:echo.b",
      ...outputs([
        "9007199254740993",
        "1.0e+2",
        "-0",
        '"\\u00e9\\ud83d\\ude00"',
        '{"b":[],"a":1}',
      ]),
      "complete",
    ],
  },
  {
    name: "alias identifies the operation",
    address: op("repeat"),
    inputs: ["1"],
    expect: ["binding:echo.b", "output:1", "complete"],
  },
  {
    name: "late failure keeps the delivered prefix",
    address: op("output-error"),
    expect: ["binding:output-error.b", "output:1", "error:custom.failed:null"],
  },
  {
    name: "refusal with absent data",
    address: op("refused"),
    expect: ["binding:refused.b", "error:ERR_REFUSED"],
  },
  {
    name: "refusal with present null data",
    address: op("refused-null"),
    expect: ["binding:refused-null.b", "error:ERR_REFUSED:null"],
  },
  {
    name: "refusal reason is exact",
    address: op("refused-reason"),
    expect: [
      "binding:refused-reason.b",
      'error:ERR_REFUSED:{"reason":"quota"}',
    ],
  },
  {
    name: "challenge names its binding and carries the exact challenge",
    address: op("challenge"),
    inputs: ["1"],
    expect: ["binding:challenge.b", `error:CONTEXT_REQUIRED:${CHALLENGE_TEXT}`],
  },
  {
    name: "a caller-made new attempt with context proceeds",
    address: op("challenge"),
    context: GRANTED_CONTEXT,
    inputs: ['"hi"'],
    expect: ["binding:challenge.b", 'output:"hi"', "complete"],
  },
  {
    name: "a challenge after output is not portable",
    address: op("output-challenge"),
    expect: [
      "binding:output-challenge.b",
      "output:1",
      "error:ERR_EXECUTION_FAILED",
    ],
  },
  {
    name: "input closure is ordered before later output",
    address: op("early-close"),
    expect: ["binding:early-close.b", "input-closed", "output:7", "complete"],
  },
  {
    name: "ambiguity is refused with candidates and no binding",
    address: op("pair"),
    expect: [
      'error:ERR_BINDING_SELECTION_REQUIRED:{"candidates":["pair.a","pair.b"]}',
    ],
  },
  {
    name: "ordered selection chooses a listed binding",
    address: op("pair", ["pair.b", "pair.a"]),
    expect: ["binding:pair.b", "output:null", "complete"],
  },
  {
    name: "selection keys must all belong to the operation",
    address: op("pair", ["pair.a", "echo.b"]),
    expect: ["error:ERR_BINDING_NOT_FOUND"],
  },
  {
    name: "selection without a usable kind fails closed",
    address: op("foreign", ["foreign.b"]),
    expect: ["error:ERR_BINDING_NOT_FOUND"],
  },
  {
    name: "no usable binding fails closed",
    address: op("foreign"),
    expect: ["error:ERR_BINDING_NOT_FOUND"],
  },
  {
    name: "unknown operation",
    address: op("missing"),
    expect: ["error:ERR_OPERATION_NOT_FOUND"],
  },
  {
    name: "empty operation name is a terminal, not admission",
    address: op(""),
    expect: ["error:ERR_OPERATION_NOT_FOUND"],
  },
  {
    name: "explicit binding bypasses selection",
    address: bind("pair.a"),
    expect: ["binding:pair.a", "output:null", "complete"],
  },
  {
    name: "unknown explicit binding",
    address: bind("missing"),
    expect: ["error:ERR_BINDING_NOT_FOUND"],
  },
  {
    name: "provider exception is a value-free execution failure",
    address: op("throw"),
    expect: ["binding:throw.b", "error:ERR_EXECUTION_FAILED"],
  },
  {
    name: "a long stream stays ordered",
    address: op("flood"),
    expect: ["binding:flood.b", ...outputs(range(1000)), "complete"],
  },
];

for (const lane of LANES) {
  for (const scenario of SCENARIOS) {
    test(`[${lane.name}] ${scenario.name}`, async () => {
      const { invoker } = lane.create();
      const call = invoke(invoker, request(scenario.address, scenario.context));
      equal(
        await transcript(call, scenario.inputs ?? []),
        scenario.expect,
        "transcript",
      );
      equal(await call.output.next(), undefined, "no frame after the terminal");
    });
  }

  test(`[${lane.name}] cancellation settles ERR_CANCELLED and ends the exchange`, async () => {
    const { invoker, kind, stats } = lane.create();
    const call = invoke(invoker, request(op("park")));
    const reading = call.output.next();
    await ticks(3);
    assert(call.control.outcome() === undefined, "still unsettled");
    call.control.cancel();
    const frame = await reading;
    equal(
      frame === undefined ? undefined : describe(frame.event),
      "error:ERR_CANCELLED",
      "cancel terminal",
    );
    equal(await call.output.next(), undefined, "exhausted");
    await ticks(5);
    if (stats !== undefined)
      assert(
        stats.aborts >= 1,
        "the outer exchange was ended, with no cancel frame",
      );
    if (kind !== undefined) equal(kind.live, 0, "provider work released");
  });

  test(`[${lane.name}] an aborted parent signal starts no work`, async () => {
    const { invoker, kind, stats } = lane.create();
    const parent = new AbortController();
    parent.abort();
    const call = invoke(invoker, request(op("echo")), parent.signal);
    // Local selection is synchronous, so its first frame names the binding (as in Rust).
    // A delegate selected nothing before cancellation and names none.
    equal(
      await transcript(call),
      lane.remote
        ? ["error:ERR_CANCELLED"]
        : ["binding:echo.b", "error:ERR_CANCELLED"],
      "transcript",
    );
    equal(kind?.calls ?? 0, 0, "no provider call");
    equal(stats?.connections ?? 0, 0, "no connection");
  });

  test(`[${lane.name}] half-close drains accepted input and is not cancellation`, async () => {
    const { invoker } = lane.create();
    const call = invoke(invoker, request(op("echo")));
    equal(await call.input.send(Json.of("5")), "accepted", "accepted");
    call.input.close();
    equal(
      await call.input.send(Json.of("6")),
      "closed",
      "no input after half-close",
    );
    equal(
      await transcript(call, [], false),
      ["binding:echo.b", "output:5", "complete"],
      "transcript",
    );
    equal(call.control.undeliveredInputs(), 0, "delivered");
  });

  test(`[${lane.name}] a challenge is never replayed implicitly`, async () => {
    const { invoker, kind, stats } = lane.create();
    const call = invoke(invoker, request(op("challenge")));
    const events = await transcript(call, ["1"]);
    equal(events[1], `error:CONTEXT_REQUIRED:${CHALLENGE_TEXT}`, "challenge");
    await ticks(3);
    if (stats !== undefined) equal(stats.connections, 1, "one exchange");
    if (kind !== undefined) {
      equal(kind.calls, 1, "one provider call");
      equal(kind.effects, 0, "no effects before a challenge");
    }
  });

  test(`[${lane.name}] provider input closure refuses later sends`, async () => {
    const { invoker } = lane.create();
    const call = invoke(invoker, request(op("early-close")));
    const first = await call.output.next();
    equal(first?.event.kind, "input-closed", "input closed first");
    await call.input.closed();
    equal(
      await call.input.send(Json.of("1")),
      "closed",
      "send after provider closure",
    );
    equal(await transcript(call, [], false), ["output:7", "complete"], "rest");
  });

  test(`[${lane.name}] accepted is not delivered`, async () => {
    const { invoker } = lane.create({ inputCapacity: 2 });
    const call = invoke(invoker, request(op("first-only")));
    equal(await call.input.send(Json.of("1")), "accepted", "first");
    equal(await call.input.send(Json.of("2")), "accepted", "second");
    call.input.close();
    equal(
      await transcript(call, [], false),
      ["binding:first-only.b", "complete"],
      "transcript",
    );
    const undelivered = call.control.undeliveredInputs();
    if (!lane.remote) {
      equal(undelivered, 1, "the provider received only the first value");
    } else {
      // Locally, a value counts as delivered once the delegate handed it to the carrier.
      await ticks(3);
      const evidence = call.control.diagnostic() as {
        written: number;
        unwritten: number;
      };
      assert(undelivered !== undefined, "settled");
      equal(
        undelivered + evidence.written + evidence.unwritten,
        2,
        "every accepted value is accounted for locally",
      );
    }
  });

  test(`[${lane.name}] breaking out of iteration abandons the attempt`, async () => {
    const { invoker } = lane.create();
    const call = invoke(invoker, request(op("server")));
    call.input.close();
    let seen = 0;
    for await (const event of call.output) {
      if (event.kind === "output") {
        seen++;
        break;
      }
    }
    equal(seen, 1, "one output read");
    const outcome = call.control.outcome();
    equal(
      outcome?.kind === "error" ? outcome.error.code : outcome?.kind,
      "ERR_CANCELLED",
      "abandoned",
    );
  });

  test(`[${lane.name}] aborting a pending read keeps the attempt usable`, async () => {
    const { invoker } = lane.create();
    const call = invoke(invoker, request(op("echo")));
    const abort = new AbortController();
    const pending = call.output.next({ signal: abort.signal });
    await ticks(3);
    abort.abort(new Error("stop waiting"));
    await rejects(pending, "the aborted read rejects");
    equal(
      await transcript(call, ["4"]),
      ["binding:echo.b", "output:4", "complete"],
      "still usable",
    );
  });

  test(`[${lane.name}] preflight reports the selected binding and challenge`, async () => {
    const { invoker } = lane.create();
    const answer = async (
      address: OperationAddress,
      context?: string,
    ): Promise<string> => {
      const admission = invoker.preflight(request(address, context));
      if (admission.status === "refused")
        return `refused:${admission.failure.kind}`;
      const result = await admission.value;
      return result.kind === "error"
        ? `error:${result.error.code}`
        : `${result.binding}:${result.challenge === null ? "null" : result.challenge.value.text}`;
    };
    equal(
      await answer(op("challenge")),
      `challenge.b:${CHALLENGE_TEXT}`,
      "challenge",
    );
    equal(
      await answer(op("challenge"), GRANTED_CONTEXT),
      "challenge.b:null",
      "no prediction with context",
    );
    equal(await answer(op("echo")), "echo.b:null", "no prediction");
    equal(
      await answer(op("pair")),
      "error:ERR_BINDING_SELECTION_REQUIRED",
      "selection",
    );
    equal(
      await answer(op("preflight-context-error")),
      "error:ERR_EXECUTION_FAILED",
      "challenge carried as an error",
    );
    equal(
      await answer(op("pair", [])),
      "refused:invalid-request",
      "empty selection is admission",
    );
  });
}
