/**
 * One invocation attempt: bounded caller input, ordered provider output and a
 * single terminal. Mirrors the Rust `openbindings-invocation` channel lifecycle
 * with Web primitives only (Promise, AbortSignal, setTimeout).
 */
import {
  bounds,
  closing,
  delivery,
  refusals,
  terminalAction,
  writeRefusal,
  type Closer,
} from "./routing.js";
import { Json, utf8Exceeds } from "./json.js";
import {
  failure,
  hasLoneSurrogate,
  InvocationError,
  isBoundaryFailure,
  SettledError,
  type BoundaryFailure,
} from "./errors.js";

/** Bounds of one attempt. Defaults: one input, four outputs, no value cap, 64 KiB errors. */
export interface InvocationLimits {
  /** Accepted inputs awaiting provider delivery. */
  readonly inputCapacity: number;
  /** Committed outputs awaiting the caller. */
  readonly outputCapacity: number;
  /** Optional per-value UTF-8 byte policy; no cap when undefined. */
  readonly maxValueBytes: number | undefined;
  /**
   * Maximum encoded terminal error or advisory challenge bytes. An error over
   * this limit becomes `ERR_EXECUTION_FAILED`, so a refusal that large no longer
   * tells the caller that nothing was done.
   */
  readonly maxErrorBytes: number;
}

/** SDK I/O credits granted to the provider per caller output read. */
export const POLL_CREDITS = bounds.credits;

const count = (n: unknown, min: number): n is number =>
  typeof n === "number" && Number.isSafeInteger(n) && n >= min;

/**
 * Read each member once into a frozen copy and check it, so no getter is
 * consulted again. With `defaults`, an absent member takes its default;
 * without, every member but `maxValueBytes` must be present.
 */
function admitLimits(
  value: unknown,
  defaults: boolean,
): InvocationLimits | BoundaryFailure {
  let read: Record<keyof InvocationLimits, unknown>;
  try {
    if (typeof value !== "object" || value === null)
      return failure("invalid-limits");
    const { inputCapacity, outputCapacity, maxValueBytes, maxErrorBytes } =
      value as Partial<Record<keyof InvocationLimits, unknown>>;
    read = defaults
      ? {
          inputCapacity:
            inputCapacity === undefined ? bounds.input : inputCapacity,
          outputCapacity:
            outputCapacity === undefined ? bounds.output : outputCapacity,
          maxValueBytes:
            maxValueBytes === undefined ? bounds.valueBytes : maxValueBytes,
          maxErrorBytes:
            maxErrorBytes === undefined ? bounds.errorBytes : maxErrorBytes,
        }
      : { inputCapacity, outputCapacity, maxValueBytes, maxErrorBytes };
  } catch {
    // A throwing getter or proxy trap is no limit.
    return failure("invalid-limits");
  }
  const { inputCapacity, outputCapacity, maxValueBytes, maxErrorBytes } = read;
  if (
    !count(inputCapacity, bounds.minCapacity) ||
    !count(outputCapacity, bounds.minCapacity) ||
    !count(maxErrorBytes, bounds.minErrorBytes)
  )
    return failure("invalid-limits");
  if (maxValueBytes !== undefined && !count(maxValueBytes, 0))
    return failure("invalid-limits");
  return Object.freeze({
    inputCapacity,
    outputCapacity,
    maxValueBytes: maxValueBytes as number | undefined,
    maxErrorBytes,
  });
}

/**
 * Complete limits from the defaults and `overrides`, read once into a frozen
 * copy. Capacities are safe integers of at least 1, `maxErrorBytes` at least
 * 256 and `maxValueBytes` at least 0; anything else is `invalid-limits`.
 */
export function invocationLimits(
  overrides: Partial<InvocationLimits> = {},
): InvocationLimits | BoundaryFailure {
  return admitLimits(overrides, true);
}

const LIMIT_MEMBERS = [
  "inputCapacity",
  "outputCapacity",
  "maxValueBytes",
  "maxErrorBytes",
] as const;
const NO_OVERRIDES: Partial<InvocationLimits> = Object.freeze({});

/**
 * Read limit overrides once into a frozen copy that can be layered without
 * reading the original again. Undefined is no overrides. Null, a non-object or
 * a member that cannot be read is refused. A present member is copied even when
 * undefined, so it still overrides a lower layer. Values are checked only by
 * `invocationLimits`, once the layers are combined.
 */
export function limitOverrides(
  value: unknown,
): Partial<InvocationLimits> | BoundaryFailure {
  if (value === undefined) return NO_OVERRIDES;
  if (typeof value !== "object" || value === null)
    return failure("invalid-limits");
  const copy: Partial<Record<keyof InvocationLimits, unknown>> = {};
  try {
    for (const member of LIMIT_MEMBERS) {
      if (member in value)
        copy[member] = (
          value as Partial<Record<keyof InvocationLimits, unknown>>
        )[member];
    }
  } catch {
    // A throwing getter or proxy trap is no limit.
    return failure("invalid-limits");
  }
  return Object.freeze(copy) as Partial<InvocationLimits>;
}

/** The single terminal of an attempt: success, or a portable InvocationError. */
export type Outcome =
  | {
      /** Successful completion. Every committed output precedes it. */
      readonly kind: "complete";
    }
  | {
      /** Unsuccessful completion with a portable error. It is final and never retried implicitly. */
      readonly kind: "error";
      /** The portable error. Only its code and data cross a hop, never local evidence. */
      readonly error: InvocationError;
    };

/** One ordered output event: a committed value, the provider's input closure, or the terminal. */
export type OutputEvent =
  | {
      /** One committed provider output, in commit order. */
      readonly kind: "output";
      /** The exact output value as the provider committed it. It may hold private data. */
      readonly value: Json;
    }
  | {
      /** The provider closed its input. Later caller sends answer "closed", and output may continue. */
      readonly kind: "input-closed";
    }
  | Outcome;

/** One output read: an event and, on the first read only, the selected binding. */
export interface OutputFrame {
  /** The selected binding, present only on the first frame of an operation invocation. */
  readonly binding: string | undefined;
  /** The event read, in commit order. */
  readonly event: OutputEvent;
}

/** Local submission result. Acceptance is not delivery; the terminal stays authoritative. */
export type WriteResult = "accepted" | "closed" | "too-large";

/** The frozen successful Outcome. */
export const COMPLETE: Outcome = Object.freeze({ kind: "complete" });

/** A frozen unsuccessful Outcome carrying `error`. */
export function errorOutcome(error: InvocationError): Outcome {
  return Object.freeze({ kind: "error", error });
}

/** @internal A handoff not passed on: local evidence, and the terminal the caller sees. */
export interface Refused {
  readonly finding: BoundaryFailure;
  readonly outcome: Outcome;
}

/** @internal Report a refusal as the shared policy states it. */
export function refused(refusal: keyof typeof refusals): Refused {
  const [kind, pointer, code] = refusals[refusal];
  return {
    finding: failure(kind, pointer),
    outcome: errorOutcome(InvocationError.of(code)),
  };
}

/**
 * Read a provider's resolved value once and rebuild it as a frozen Outcome, or
 * undefined if it is not one. Nothing later re-reads a provider getter, so an
 * unstable or throwing one can neither change the terminal nor strand settlement.
 */
export function snapshotOutcome(value: unknown): Outcome | undefined {
  try {
    if (typeof value !== "object" || value === null) return undefined;
    const { kind } = value as { kind?: unknown };
    if (kind === "complete") return COMPLETE;
    if (kind !== "error") return undefined;
    const { error } = value as { error?: unknown };
    // A genuine InvocationError is frozen and carries only admitted Json.
    return InvocationError.is(error) ? errorOutcome(error) : undefined;
  } catch {
    // A throwing getter or proxy trap is not an Outcome.
    return undefined;
  }
}

/** Wake-all notification; waiters re-check their condition. */
class Signal {
  #waiters = new Set<() => void>();

  wait(abort?: AbortSignal): Promise<void> {
    return new Promise((resolve, reject) => {
      if (abort?.aborted) {
        reject(abort.reason);
        return;
      }
      let detach: (() => void) | undefined;
      const remove = (): void => {
        this.#waiters.delete(done);
        // Cleanup cannot strand another waiter or change the wake reason.
        try {
          detach?.();
        } catch {
          // Listener removal is host-owned.
        }
      };
      const done = (): void => {
        resolve();
        remove();
      };
      const onAbort = (): void => {
        try {
          reject(abort?.reason);
        } catch (error) {
          reject(error);
        }
        remove();
      };
      this.#waiters.add(done);
      if (abort) {
        try {
          detach = observeAbort(abort, onAbort);
          // A subscription can itself synchronously wake this waiter.
          if (!this.#waiters.has(done)) remove();
        } catch (error) {
          this.#waiters.delete(done);
          reject(error);
        }
      }
    });
  }

  notify(): void {
    const waiters = [...this.#waiters];
    this.#waiters.clear();
    for (const waiter of waiters) waiter();
  }
}

/** Operation-level hooks given to `Invocation.create` start functions. */
export interface AttemptScope {
  /** Name the selected binding once, before the caller has read any frame. */
  selectBinding(key: string): boolean;
  /** Record local value-free evidence; the first finding is kept. */
  recordFinding(finding: BoundaryFailure): void;
}

/**
 * Provider work for `Invocation.create`, started on the first output read.
 * `signal` aborts once the attempt settles, for any reason.
 */
export type StartFn = (
  io: ProviderIo,
  signal: AbortSignal,
  scope: AttemptScope,
) => Promise<Outcome>;

// Handles are made only for an Attempt; each class's static block assigns its factory.
/** @internal Check the attempt owner again just before a transport handoff. */
export let refreshOwner: (io: ProviderIo) => void;
let makeProviderIo: (attempt: Attempt) => ProviderIo;
let makeInput: (attempt: Attempt) => InvocationInput;
let makeControl: (attempt: Attempt) => InvocationControl;
let makeOutput: (attempt: Attempt, start: () => void) => InvocationOutput;

class Attempt {
  readonly limits: InvocationLimits;
  readonly local = new AbortController();
  readonly caller = new Signal();
  readonly provider = new Signal();
  input: Json[] = [];
  undelivered = 0;
  received = 0;
  queue: Json[] = [];
  // Values still ahead of the pending notice. A notice costs no output slot.
  beforeInputClosed: number | undefined;
  callerClosed = false;
  providerClosed = false;
  terminal: Outcome | undefined;
  finding: BoundaryFailure | undefined;
  diagnostic: unknown;
  emitted = false;
  selected: string | undefined;
  started = false;
  framesRead = 0;
  reading = false;
  credits = POLL_CREDITS;
  yieldPending = false;
  // A stopped event on a host without signal composition may never reach
  // the listener. Recheck at the next handoff, including resumed waits.
  refreshAbort: (() => void) | undefined;
  detach: (() => void) | undefined;

  constructor(limits: InvocationLimits) {
    this.limits = limits;
  }

  notify(): void {
    this.provider.notify();
    this.caller.notify();
  }

  record(finding: BoundaryFailure): void {
    if (this.terminal === undefined) this.finding ??= finding;
  }

  /** Select the terminal once. Committed outputs stay ahead of it. */
  settle(outcome: Outcome, finding?: BoundaryFailure): boolean {
    const settled = this.terminal !== undefined;
    const error =
      !settled && outcome.kind === "error" ? outcome.error : undefined;
    const oversized =
      error !== undefined &&
      utf8Exceeds(error.toText(), this.limits.maxErrorBytes);
    const action = terminalAction(
      settled,
      oversized,
      this.emitted,
      error?.code,
    );
    if (action === "PreserveSettled") return false;
    let final = outcome;
    if (action !== "Pass") {
      const refusal = refused(action);
      this.record(refusal.finding);
      final = refusal.outcome;
    }
    if (finding !== undefined) this.record(finding);
    this.terminal = final;
    this.endInput("Settlement");
    const detach = this.detach;
    this.detach = undefined;
    this.refreshAbort = undefined;
    // Publish final counts to the connected relay before removing the
    // caller's listener. Its cleanup may read the terminal synchronously.
    this.local.abort(
      new SettledError(
        final.kind === "error" ? final.error : InvocationError.cancelled(),
      ),
    );
    try {
      detach?.();
    } catch {
      // The parent signal's listener is not ours to keep; the terminal stands and waiters still wake.
    }
    this.notify();
    return true;
  }

  /** Spend one credit of the active caller read; false parks provider I/O. */
  credit(): boolean {
    if (this.terminal !== undefined) return true;
    if (!this.reading) return false;
    if (this.credits > 0) {
      this.credits--;
      return true;
    }
    if (!this.yieldPending) {
      // Yield to the host event loop, then renew credits for the same read.
      this.yieldPending = true;
      setTimeout(() => {
        this.yieldPending = false;
        this.credits = POLL_CREDITS;
        this.provider.notify();
      }, 0);
    }
    return false;
  }

  /** Store what the shared rule says this closure does. */
  private endInput(by: Closer): void {
    const { discard, notice } = closing(by, this.providerClosed);
    if (by === "Caller") this.callerClosed = true;
    else this.providerClosed = true;
    if (notice) this.beforeInputClosed = this.queue.length;
    if (discard) this.input = [];
  }

  closeInput(by: Closer): void {
    this.refreshAbort?.();
    this.endInput(by);
    this.notify();
  }
}

/** Provider handles: receive input, commit output, close input. Made only by the lifecycle. */
export class ProviderIo {
  readonly #a: Attempt;

  private constructor(attempt: Attempt) {
    this.#a = attempt;
    Object.freeze(this);
  }

  static {
    refreshOwner = (io) => io.#a.refreshAbort?.();
    makeProviderIo = (attempt) => new ProviderIo(attempt);
  }

  /** One value, or undefined at graceful end of input. Rejects with SettledError after failure. */
  async receive(): Promise<Json | undefined> {
    const a = this.#a;
    for (;;) {
      a.refreshAbort?.();
      if (a.terminal?.kind === "error")
        throw new SettledError(a.terminal.error);
      const ready = a.input.length > 0 || a.providerClosed || a.callerClosed;
      if (ready && a.credit()) {
        const value = a.input.shift();
        if (value !== undefined) {
          a.undelivered--;
          a.received++;
          a.caller.notify();
        }
        return value;
      }
      await a.provider.wait();
    }
  }

  /** Values `receive` has returned to this provider. Fixed once the attempt settles. */
  get received(): number {
    return this.#a.received;
  }

  /** Commit one output under backpressure. Resolution means committed, not read. */
  async send(value: Json): Promise<void> {
    const a = this.#a;
    // Checked once and only while unsettled: a settled attempt costs no size work.
    let refusal: Refused | undefined;
    if (a.terminal === undefined) {
      const max = a.limits.maxValueBytes;
      if (!Json.is(value))
        refusal = {
          finding: failure("invalid-value", "/output"),
          outcome: errorOutcome(InvocationError.executionFailed()),
        };
      else if (max !== undefined && value.exceeds(max))
        refusal = refused("OutputResourceLimit");
    }
    for (;;) {
      a.refreshAbort?.();
      if (a.terminal !== undefined) {
        throw new SettledError(
          a.terminal.kind === "error"
            ? a.terminal.error
            : InvocationError.cancelled(),
        );
      }
      if (
        (refusal !== undefined || a.queue.length < a.limits.outputCapacity) &&
        a.credit()
      ) {
        if (refusal !== undefined) {
          a.settle(refusal.outcome, refusal.finding);
          continue;
        }
        a.queue.push(value);
        a.emitted = true;
        a.caller.notify();
        return;
      }
      await a.provider.wait();
    }
  }

  /** Decline further input, release unread values and schedule InputClosed after committed outputs. */
  closeInput(): void {
    this.#a.closeInput("Provider");
  }

  /** Local diagnostic for the host. Never enters a frame or outcome. */
  reportDiagnostic(diagnostic: unknown): void {
    if (this.#a.terminal === undefined) this.#a.diagnostic = diagnostic;
  }
}

/** Sole caller input owner. It never drives provider work. */
export class InvocationInput {
  readonly #a: Attempt;

  private constructor(attempt: Attempt) {
    this.#a = attempt;
    Object.freeze(this);
  }

  static {
    makeInput = (attempt) => new InvocationInput(attempt);
  }

  /**
   * Accept one value into the bounded queue. Aborting a pending send rejects
   * with the signal's reason and submits nothing.
   */
  async send(
    value: Json,
    options: { signal?: AbortSignal } = {},
  ): Promise<WriteResult> {
    const a = this.#a;
    const signal = options.signal;
    if (!Json.is(value))
      throw Object.assign(new TypeError("not an admitted Json value"), {
        code: "invalid-value",
      });
    if (signal?.aborted) throw signal.reason;
    a.refreshAbort?.();
    const max = a.limits.maxValueBytes;
    const refusal = writeRefusal(
      a.callerClosed || a.providerClosed,
      () => max !== undefined && value.exceeds(max),
    );
    if (refusal !== undefined) return refusal;
    for (;;) {
      if (signal?.aborted) throw signal.reason;
      if (a.callerClosed || a.providerClosed) return "closed";
      if (a.input.length < a.limits.inputCapacity) {
        a.input.push(value);
        a.undelivered++;
        a.provider.notify();
        return "accepted";
      }
      await a.caller.wait(signal);
      a.refreshAbort?.();
    }
  }

  /** Half-close: no further values. Already accepted values still drain. Not cancellation. */
  close(): void {
    this.#a.closeInput("Caller");
  }

  /** Whether either side has closed input, so `send` answers "closed". */
  get isClosed(): boolean {
    return this.#a.callerClosed || this.#a.providerClosed;
  }

  /** Wait until either side has closed input. */
  async closed(): Promise<void> {
    while (!this.isClosed) await this.#a.caller.wait();
  }
}

/** Observation and cancellation; it never drives work. */
export class InvocationControl {
  readonly #a: Attempt;

  private constructor(attempt: Attempt) {
    this.#a = attempt;
    Object.freeze(this);
  }

  static {
    makeControl = (attempt) => new InvocationControl(attempt);
  }

  /** Settle as ERR_CANCELLED if unsettled. No rollback or external-stop claim. */
  cancel(): void {
    this.#a.settle(errorOutcome(InvocationError.cancelled()));
  }

  /** Winning terminal; queued outputs may still precede its event. */
  outcome(): Outcome | undefined {
    return this.#a.terminal;
  }

  /** Undefined while unsettled; then accepted values never returned by a provider receive. */
  undeliveredInputs(): number | undefined {
    return this.#a.terminal === undefined ? undefined : this.#a.undelivered;
  }

  /** First local value-free finding of this attempt, if any. Never part of the portable outcome. */
  boundaryFailure(): BoundaryFailure | undefined {
    return this.#a.finding;
  }

  /** Latest provider diagnostic. May hold private data; apply a disclosure policy. */
  diagnostic(): unknown {
    return this.#a.diagnostic;
  }
}

/** Sole output owner. Reading it is what drives provider work. */
export class InvocationOutput implements AsyncIterable<OutputEvent> {
  readonly #a: Attempt;
  readonly #start: () => void;
  #exhausted = false;
  #reading = false;

  private constructor(attempt: Attempt, start: () => void) {
    this.#a = attempt;
    this.#start = start;
    Object.freeze(this);
  }

  static {
    makeOutput = (attempt, start) => new InvocationOutput(attempt, start);
  }

  /**
   * Read one ordered frame, driving the provider meanwhile. After the terminal
   * every read returns undefined. Aborting a pending read keeps the invocation
   * reusable. Concurrent reads are refused with TypeError code `concurrent-read`.
   */
  async next(
    options: { signal?: AbortSignal } = {},
  ): Promise<OutputFrame | undefined> {
    if (this.#exhausted) return undefined;
    if (this.#reading)
      throw Object.assign(new TypeError("an output read is already pending"), {
        code: "concurrent-read",
      });
    const a = this.#a;
    this.#reading = true;
    try {
      this.#start();
      a.reading = true;
      a.credits = POLL_CREDITS;
      a.provider.notify();
      for (;;) {
        if (options.signal?.aborted) throw options.signal.reason;
        a.refreshAbort?.();
        const event = this.#take();
        if (event !== undefined) {
          const binding = a.framesRead === 0 ? a.selected : undefined;
          a.framesRead++;
          return Object.freeze({ binding, event });
        }
        await a.caller.wait(options.signal);
      }
    } finally {
      a.reading = false;
      this.#reading = false;
    }
  }

  #take(): OutputEvent | undefined {
    const a = this.#a;
    switch (
      delivery(
        a.terminal !== undefined,
        a.queue.length > 0,
        a.beforeInputClosed === 0,
      )
    ) {
      case "InputClosed":
        a.beforeInputClosed = undefined;
        return { kind: "input-closed" };
      case "Output": {
        const value = a.queue.shift()!;
        if (a.beforeInputClosed) a.beforeInputClosed--;
        a.provider.notify();
        return { kind: "output", value };
      }
      case "Terminal":
        this.#exhausted = true;
        return a.terminal;
      case "Wait":
        return undefined;
    }
  }

  /** Abandon: cancel if unsettled and release unread outputs (Rust's drop). */
  abandon(): void {
    this.#a.settle(errorOutcome(InvocationError.cancelled()));
    this.#a.queue = [];
    this.#exhausted = true;
  }

  /** Events without bindings. Breaking out of the loop abandons the attempt. */
  async *[Symbol.asyncIterator](): AsyncGenerator<
    OutputEvent,
    void,
    undefined
  > {
    try {
      for (;;) {
        const frame = await this.next();
        if (frame === undefined) return;
        yield frame.event;
      }
    } finally {
      if (!this.#exhausted) this.abandon();
    }
  }
}

/** A lazy attempt. Provider work starts only when output is first read. */
export class Invocation {
  /** Caller input: send values, then half-close. */
  readonly input: InvocationInput;
  /** Ordered output; reading it drives provider work. */
  readonly output: InvocationOutput;
  /** Observation and cancellation. */
  readonly control: InvocationControl;
  readonly #attempt: Attempt;

  private constructor(attempt: Attempt, start: () => void) {
    this.#attempt = attempt;
    this.input = makeInput(attempt);
    this.output = makeOutput(attempt, start);
    this.control = makeControl(attempt);
    // A serving host relays these handles; nobody may swap them after construction.
    Object.freeze(this);
  }

  /** Whether `value` was made by `create`, so its frames come from this lifecycle. */
  static is(value: unknown): value is Invocation {
    return typeof value === "object" && value !== null && #attempt in value;
  }

  /**
   * Third-party constructor (Rust `Invocation::new`). `start` runs on the first
   * output read with connected I/O, the attempt's local signal and operation
   * hooks. Operation-owned codes are permitted. A thrown or rejected value, or a
   * resolved value that is not an Outcome, becomes ERR_EXECUTION_FAILED and is
   * kept as a local diagnostic. The resolved value is read once (`snapshotOutcome`).
   *
   * `selected` names a binding an operation invoker chose before construction;
   * it is fixed before an already-aborted `external` can settle the attempt.
   * It and `scope.selectBinding` are the only ways to name a binding: a holder
   * of the Invocation cannot.
   *
   * `limits` is read once into a frozen copy and held to `invocationLimits`'
   * rules, with every member but `maxValueBytes` required. Anything else
   * (zero capacity, NaN, a throwing getter) throws TypeError code
   * `invalid-limits` and starts nothing.
   *
   * `external` is not admitted here (entry points do that with `admitOptions`).
   * If reading its `aborted` or subscribing to it throws, the attempt settles
   * ERR_EXECUTION_FAILED with local `invalid-request` evidence before any work.
   */
  static create(
    limits: InvocationLimits,
    external: AbortSignal | undefined,
    start: StartFn,
    selected?: string,
  ): Invocation {
    const admitted = admitLimits(limits, false);
    if (isBoundaryFailure(admitted)) {
      throw Object.assign(new TypeError("invalid invocation limits"), {
        code: "invalid-limits",
      });
    }
    const a = new Attempt(admitted);
    if (selected !== undefined && validKey(selected)) a.selected = selected;
    if (external !== undefined) {
      const onAbort = (): void => {
        a.settle(errorOutcome(InvocationError.cancelled()));
      };
      const unreadable = (): void => {
        a.settle(
          errorOutcome(InvocationError.executionFailed()),
          failure("invalid-request"),
        );
      };
      try {
        if (external.aborted) onAbort();
        else {
          a.refreshAbort = () => {
            try {
              if (external.aborted) onAbort();
            } catch {
              unreadable();
            }
          };
          const detach = observeAbort(external, onAbort);
          if (a.terminal !== undefined) detach();
          else a.detach = detach;
        }
      } catch {
        unreadable();
      }
    }
    const io = makeProviderIo(a);
    const scope: AttemptScope = Object.freeze({
      selectBinding(key: string): boolean {
        if (typeof key === "string" && hasLoneSurrogate(key)) {
          a.record(failure("unpaired-string", "/binding"));
          return false;
        }
        // Identity is fixed once the caller reads a frame or the attempt settles.
        if (
          !validKey(key) ||
          a.selected !== undefined ||
          a.framesRead > 0 ||
          a.terminal !== undefined
        ) {
          a.record(failure("selected-binding-late", "/binding"));
          return false;
        }
        a.selected = key;
        return true;
      },
      recordFinding(finding: BoundaryFailure): void {
        a.record(finding);
      },
    });
    const begin = (): void => {
      if (a.started) return;
      a.started = true;
      // An earlier listener can request the first frame during abort
      // dispatch, before our listener observes the same signal.
      a.refreshAbort?.();
      if (a.terminal !== undefined) return;
      let work: Promise<unknown>;
      try {
        // Tolerate a start function that returns a non-promise despite its type.
        work = Promise.resolve(start(io, a.local.signal, scope));
      } catch (cause) {
        work = Promise.reject(cause);
      }
      work.then(
        (value) => {
          // Settle only ever sees a frozen snapshot, so it cannot throw and strand the attempt.
          const outcome = snapshotOutcome(value);
          a.refreshAbort?.();
          if (outcome !== undefined) {
            a.settle(outcome);
          } else if (a.terminal === undefined) {
            a.diagnostic = value;
            a.settle(
              errorOutcome(InvocationError.executionFailed()),
              failure("invalid-outcome"),
            );
          }
        },
        (cause: unknown) => {
          a.refreshAbort?.();
          if (a.terminal !== undefined) return;
          a.diagnostic = cause;
          a.settle(
            errorOutcome(InvocationError.executionFailed()),
            failure("provider-exception"),
          );
        },
      );
    };
    return new Invocation(a, begin);
  }
}

/** A nonempty Unicode scalar string, as every binding key is. */
function validKey(key: unknown): key is string {
  return typeof key === "string" && key.length > 0 && !hasLoneSurrogate(key);
}

/** @internal Keep withdrawal private. A provider can stop event propagation
 * on its own signal without preventing the caller's wait from ending. */
export function preflightLifetime<T>(
  external: AbortSignal | undefined,
  cancelled: T,
) {
  const local = new AbortController();
  let abandon!: () => void;
  const abandoned = new Promise<T>((resolve) => {
    abandon = () => resolve(cancelled);
  });
  const onAbort = (): void => {
    abandon();
    let reason: unknown;
    try {
      reason = external?.reason;
    } catch {
      // An unreadable reason still cancels, with the default reason.
    }
    local.abort(reason);
  };
  let detach: (() => void) | undefined;
  return {
    signal: local.signal,
    wait<R>(start: (signal: AbortSignal) => Promise<R>): Promise<R | T> {
      let work: Promise<R>;
      try {
        work = start(local.signal);
      } catch (cause) {
        work = Promise.reject(cause);
      }
      // Withdrawal inside start precedes its return. Subscribe to both,
      // even when cancellation won, so later failures are observed.
      return Promise.race([abandoned, work]);
    },
    listen(): void {
      if (external) detach = observeAbort(external, onAbort);
    },
    // A host without composition may lose the event. Check on resumption
    // only for a missed notice. Otherwise preserve the normal race order.
    missed(): boolean {
      if (local.signal.aborted || !external?.aborted) return false;
      onAbort();
      return true;
    },
    dispose(): void {
      try {
        detach?.();
      } catch {
        // The caller's listener is not ours to keep, and the answer stands.
      }
      local.abort();
    },
  };
}

/** @internal Preserve caller listener order. Also listen on a dependent signal
 * when available, so another listener stopping propagation cannot hide abort. */
export function observeAbort(
  external: AbortSignal,
  onAbort: () => void,
): () => void {
  let notice: AbortSignal | undefined;
  if (
    typeof AbortSignal !== "undefined" &&
    typeof AbortSignal.any === "function"
  ) {
    try {
      notice = AbortSignal.any([external]);
    } catch {
      // A host can accept a signal for events without supporting composition.
    }
  }
  const detach = (): void => {
    try {
      notice?.removeEventListener("abort", notify);
    } finally {
      external.removeEventListener("abort", notify);
    }
  };
  let delivered = false;
  function notify(): void {
    if (!delivered) {
      delivered = true;
      onAbort();
    }
  }
  try {
    notice?.addEventListener("abort", notify, { once: true });
    external.addEventListener("abort", notify, { once: true });
    if (external.aborted) notify();
  } catch (error) {
    detach();
    throw error;
  }
  return detach;
}
