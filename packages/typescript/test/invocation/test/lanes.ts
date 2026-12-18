/** Invocation lanes that must be indistinguishable to a caller of the operation contract. */
import {
  admitInterface,
  Context,
  DefaultOperationInvoker,
  isBoundaryFailure,
  Json,
  loopback,
  RemoteOperationInvoker,
  serveOperationInvoker,
  servePreflight,
  type Invocation,
  type InterfaceView,
  type InvocationLimits,
  type LoopbackOptions,
  type LoopbackStats,
  type OperationAddress,
  type OperationInvoker,
  type OperationRequest,
  type OutputEvent,
  type ServeOptions,
} from "./sdk.ts";
import { DOCUMENT_TEXT } from "./data.ts";
import { delegateFixture, fixturePreflight } from "./delegate-fixture.ts";
import { FixtureKind } from "./fixture-kind.ts";

/** Serving host configuration. The SDK has no default admission, so every serving fixture names the synthetic one. */
export const HOST: ServeOptions = Object.freeze({ admit: admitInterface });

export interface LaneInstance {
  readonly invoker: OperationInvoker;
  /** The in-process kind when one runs behind this lane. */
  readonly kind: FixtureKind | undefined;
  /** The outermost loopback, when the lane is remote. */
  readonly stats: LoopbackStats | undefined;
}

export interface Lane {
  readonly name: string;
  readonly remote: boolean;
  create(
    limits?: Partial<InvocationLimits>,
    carrier?: LoopbackOptions,
  ): LaneInstance;
}

export const LANES: readonly Lane[] = [
  {
    name: "local",
    remote: false,
    create(limits) {
      const kind = new FixtureKind();
      return {
        invoker: new DefaultOperationInvoker(kind, limits),
        kind,
        stats: undefined,
      };
    },
  },
  {
    name: "remote>fixture",
    remote: true,
    create(limits, carrier) {
      const { connect, stats } = loopback(delegateFixture, carrier);
      const invoker = new RemoteOperationInvoker(
        limits === undefined
          ? { connect, preflight: fixturePreflight }
          : { connect, preflight: fixturePreflight, limits },
      );
      return { invoker, kind: undefined, stats };
    },
  },
  {
    name: "remote>serve(local)",
    remote: true,
    create(limits, carrier) {
      const kind = new FixtureKind();
      const inner = new DefaultOperationInvoker(kind, limits);
      const { connect, stats } = loopback(
        (end) => serveOperationInvoker(inner, end, HOST),
        carrier,
      );
      const invoker = new RemoteOperationInvoker(
        limits === undefined
          ? { connect, preflight: servePreflight(inner, HOST) }
          : { connect, preflight: servePreflight(inner, HOST), limits },
      );
      return { invoker, kind, stats };
    },
  },
  {
    name: "remote>serve(remote>fixture)",
    remote: true,
    create(limits, carrier) {
      const innerHop = loopback(delegateFixture);
      const inner = new RemoteOperationInvoker({
        connect: innerHop.connect,
        preflight: fixturePreflight,
      });
      const { connect, stats } = loopback(
        (end) => serveOperationInvoker(inner, end, HOST),
        carrier,
      );
      const invoker = new RemoteOperationInvoker(
        limits === undefined
          ? { connect, preflight: servePreflight(inner, HOST) }
          : { connect, preflight: servePreflight(inner, HOST), limits },
      );
      return { invoker, kind: undefined, stats };
    },
  },
];

const view = admitInterface(DOCUMENT_TEXT);
if (isBoundaryFailure(view)) throw new TypeError("synthetic document refused");
export const VIEW: InterfaceView = view;

export const op = (
  name: string,
  selection?: readonly string[],
): OperationAddress =>
  selection === undefined
    ? { kind: "operation", name }
    : { kind: "operation", name, selection };
export const bind = (binding: string): OperationAddress => ({
  kind: "binding",
  binding,
});

export function request(
  address: OperationAddress,
  context?: string,
): OperationRequest {
  let admitted: Context | undefined;
  if (context !== undefined) {
    const parsed = Context.parse(Json.of(context));
    if (isBoundaryFailure(parsed))
      throw new TypeError("synthetic context refused");
    admitted = parsed;
  }
  return { interface: VIEW, address, context: admitted };
}

export function describe(event: OutputEvent): string {
  switch (event.kind) {
    case "output":
      return `output:${event.value.text}`;
    case "input-closed":
      return "input-closed";
    case "complete":
      return "complete";
    case "error":
      return event.error.data === undefined
        ? `error:${event.error.code}`
        : `error:${event.error.code}:${event.error.data.text}`;
  }
}

export function invoke(
  invoker: OperationInvoker,
  req: OperationRequest,
  signal?: AbortSignal,
): Invocation {
  const admission = invoker.invoke(req, signal === undefined ? {} : { signal });
  if (admission.status === "refused")
    throw new TypeError(`refused: ${admission.failure.kind}`);
  return admission.value;
}

/** Send inputs while reading every frame; returns the caller-visible transcript. */
export async function transcript(
  invocation: Invocation,
  inputs: readonly string[] = [],
  close = true,
): Promise<string[]> {
  const sending = (async () => {
    for (const text of inputs) {
      if ((await invocation.input.send(Json.of(text))) !== "accepted") break;
    }
    if (close) invocation.input.close();
  })();
  const events: string[] = [];
  for (;;) {
    const frame = await invocation.output.next();
    if (frame === undefined) break;
    if (frame.binding !== undefined) events.push(`binding:${frame.binding}`);
    events.push(describe(frame.event));
  }
  await sending;
  return events;
}

export const range = (n: number): string[] =>
  Array.from({ length: n }, (_, i) => String(i));
