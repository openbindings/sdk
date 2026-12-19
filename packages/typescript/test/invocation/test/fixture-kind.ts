/** In-process synthetic kind implementing every mode against ProviderIo. */
import {
  COMPLETE,
  ContextChallenge,
  errorOutcome,
  InvocationError,
  Json,
  type BindingInvoker,
  type BindingRequest,
  type CanActOnKind,
  type Outcome,
  type PreflightAnswer,
  type ProviderIo,
} from "./sdk.ts";
import { CHALLENGE_TEXT, KIND, type Mode } from "./data.ts";

const CHALLENGE = ContextChallenge.parse(
  Json.of(CHALLENGE_TEXT),
) as ContextChallenge;

function modeOf(request: BindingRequest): Mode {
  const data = request.interface.binding(request.binding)?.data;
  return (data === undefined ? "empty" : JSON.parse(data.text)) as Mode;
}

function granted(request: BindingRequest): boolean {
  if (request.context === undefined) return false;
  const value: unknown = JSON.parse(request.context.value.text);
  return (
    typeof value === "object" &&
    value !== null &&
    (value as Record<string, unknown>)["accessToken"] === "granted"
  );
}

export class FixtureKind implements BindingInvoker, CanActOnKind {
  calls = 0;
  effects = 0;
  live = 0;

  canActOn(kind: string): boolean {
    return kind === KIND;
  }

  async handlePreflight(request: BindingRequest): Promise<PreflightAnswer> {
    const mode = modeOf(request);
    if (mode === "preflight-context-error")
      return { kind: "error", error: InvocationError.challenge(CHALLENGE) };
    if (mode === "challenge" && !granted(request))
      return { kind: "answer", challenge: CHALLENGE };
    return { kind: "answer", challenge: null };
  }

  async handleInvoke(
    request: BindingRequest,
    io: ProviderIo,
    signal: AbortSignal,
  ): Promise<Outcome> {
    this.calls++;
    this.live++;
    try {
      return await this.#run(modeOf(request), request, io, signal);
    } finally {
      this.live--;
    }
  }

  async #echo(io: ProviderIo): Promise<Outcome> {
    for (
      let value = await io.receive();
      value !== undefined;
      value = await io.receive()
    ) {
      this.effects++;
      await io.send(value);
    }
    return COMPLETE;
  }

  async #run(
    mode: Mode,
    request: BindingRequest,
    io: ProviderIo,
    signal: AbortSignal,
  ): Promise<Outcome> {
    switch (mode) {
      case "empty":
      case "preflight-context-error":
        return COMPLETE;
      case "null":
        await io.send(Json.of("null"));
        return COMPLETE;
      case "echo":
        return this.#echo(io);
      case "count": {
        let n = 0;
        while ((await io.receive()) !== undefined) n++;
        await io.send(Json.of(String(n)));
        return COMPLETE;
      }
      case "server":
        io.closeInput();
        for (let i = 0; i < 23; i++) await io.send(Json.of(String(i)));
        return COMPLETE;
      case "duplex": {
        const read = (async () => {
          let n = 0;
          while ((await io.receive()) !== undefined) n++;
          return n;
        })();
        for (let i = 0; i < 37; i++) await io.send(Json.of(String(i)));
        return (await read) === 37
          ? COMPLETE
          : errorOutcome(InvocationError.executionFailed());
      }
      case "early-close":
        io.closeInput();
        await io.send(Json.of("7"));
        return COMPLETE;
      case "output-error":
        await io.send(Json.of("1"));
        return errorOutcome(
          InvocationError.of("custom.failed", Json.of("null")),
        );
      case "refused":
        return errorOutcome(InvocationError.refused());
      case "refused-null":
        return errorOutcome(InvocationError.refused(Json.of("null")));
      case "refused-reason":
        return errorOutcome(
          InvocationError.refused(Json.of('{"reason":"quota"}')),
        );
      case "challenge":
        // No effect and no output before the challenge; the caller decides any new attempt.
        return granted(request)
          ? this.#echo(io)
          : errorOutcome(InvocationError.challenge(CHALLENGE));
      case "output-challenge":
        await io.send(Json.of("1"));
        return errorOutcome(InvocationError.challenge(CHALLENGE));
      case "first-only":
        if ((await io.receive()) !== undefined) this.effects++;
        return COMPLETE;
      case "park":
        await new Promise<void>((resolve) => {
          if (signal.aborted) resolve();
          else
            signal.addEventListener("abort", () => resolve(), { once: true });
        });
        return errorOutcome(InvocationError.cancelled());
      case "throw":
        throw new Error("synthetic private detail");
      case "flood":
        for (let i = 0; i < 1000; i++) {
          await io.send(Json.of(String(i)));
          this.effects++;
        }
        return COMPLETE;
      case "big-error":
        return errorOutcome(
          InvocationError.of("example.big", Json.string("x".repeat(600))),
        );
      case "reserved":
        return errorOutcome(
          InvocationError.of("ERR_BINDING_SELECTION_REQUIRED"),
        );
    }
  }
}
