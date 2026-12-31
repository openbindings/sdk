/**
 * Node-only loopback network integration test, from packages/typescript:
 * `node test/invocation/net/tcp-loopback.ts [filter]` (see ../README.md).
 *
 * A TCP server on 127.0.0.1 (ephemeral port) hosts `serveOperationInvoker` over
 * a `DefaultOperationInvoker`; the client is a `RemoteOperationInvoker` dialing
 * it. All network code lives in this file. Frames are delimited as
 * `<UTF-16 length>:<exact JSON text>`: a test-only carrier choice, not part of
 * the library and not a new wire protocol. `FrameCarrier.end` is a TCP FIN and
 * `abort` an RST, so the serving host can tell an orderly end from loss. Every
 * socket is opened with `allowHalfOpen: true` on both sides, so a FIN ends one
 * direction only and the other keeps carrying frames until its own FIN.
 *
 * One case carries the frames in an HTTP request instead, one per line, because
 * the end of a complete request shows that its sender finished. A FIN does not.
 *
 * A host socket paused by backpressure is not read, so a peer's RST may go
 * unseen there. The host therefore bounds each continuous pause by its own
 * deadline and then resets the connection itself, recorded as "pause-deadline"
 * rather than as an observed reset. That deadline is carrier policy in this test
 * only: no invocation has a timeout, and no frame reports it.
 */
import {
  connect as dial,
  createServer,
  type Server,
  type Socket,
} from "node:net";
import {
  createServer as createHttpServer,
  type IncomingMessage,
  type ServerResponse,
} from "node:http";
import { spawn } from "node:child_process";
import { initialize } from "../../../dist/index.js";
import {
  DefaultOperationInvoker,
  Json,
  RemoteOperationInvoker,
  serveOperationInvoker,
  type Connect,
  type FrameCarrier,
  type FrameServerEnd,
  type Invocation,
  type RemoteInputEvidence,
} from "../test/sdk.ts";
import { CHALLENGE_TEXT, DOCUMENT_TEXT } from "../test/data.ts";
import {
  AssertionError,
  assert,
  equal,
  report,
  run,
  test,
} from "../test/harness.ts";

// Both fixtures parse JSON at import time, in this TCP runner's own process.
await initialize();
const { FixtureKind } = await import("../test/fixture-kind.ts");
const { describe, HOST, invoke, op, range, request, transcript } = await import(
  "../test/lanes.ts"
);

type NodeProcess = {
  argv?: string[];
  execPath?: string;
  exitCode?: number;
  exit?: (code: number) => never;
};
const nodeProcess = (globalThis as { process?: NodeProcess }).process;

function execPath(): string {
  const path = nodeProcess?.execPath;
  assert(path !== undefined, "this file runs under Node");
  return path;
}

/** Largest frame either side accepts, in UTF-16 units; a larger declared length ends the connection. */
const MAX_FRAME_UNITS = 1 << 20;
const MAX_HEADER = String(MAX_FRAME_UNITS).length;
/** Frames parsed but not yet read before the socket is paused. */
const READ_CAPACITY = 4;
/** Every cleanup wait in this file is bounded by this. */
const BOUND_MS = 2000;
/** Starting another Node process may take longer than any wait on one that is already running. */
const PROCESS_MS = 15_000;
/**
 * The host's choice of how long one continuous pause of a served socket may last before the host
 * releases the connection. Provisional: long enough that no orderly test here pauses that long,
 * short enough to keep the backpressure tests quick. Client sockets have no deadline.
 */
const PAUSE_DEADLINE_MS = 500;
/**
 * Node starts a timer from its cached loop time, which can trail `performance.now()` by a few
 * milliseconds, so a measured pause may look that much shorter than the deadline that ended it.
 */
const TIMER_SLACK_MS = 5;
const CLOSE_FRAME = '{"kind":"close"}';

const delay = (ms: number): Promise<void> =>
  new Promise((resolve) => setTimeout(resolve, ms));

function unref(timer: ReturnType<typeof setTimeout>): void {
  (timer as unknown as { unref?: () => void }).unref?.();
}

async function within<T>(
  promise: Promise<T>,
  what: string,
  ms = BOUND_MS,
): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      promise,
      new Promise<never>((_, reject) => {
        timer = setTimeout(
          () => reject(new AssertionError(`${what}: not within ${ms} ms`)),
          ms,
        );
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

async function until(
  condition: () => boolean,
  what: string,
  ms = BOUND_MS,
): Promise<void> {
  const deadline = Date.now() + ms;
  while (!condition()) {
    if (Date.now() > deadline)
      throw new AssertionError(`${what}: not within ${ms} ms`);
    await delay(5);
  }
}

/**
 * Why a connection ended, as this side knows it; the first one recorded wins. "peer-reset" is an
 * observation (the RST was read). "pause-deadline" is a local resource decision: it says nothing
 * about whether the peer is alive, reset or merely slow.
 */
type CloseReason =
  | "peer-reset"
  | "socket-error"
  | "pause-deadline"
  | "frame-violation"
  | "local-abort"
  | "closed";

const framedText = (frame: string): string => `${frame.length}:${frame}`;

/** One TCP connection carrying length-prefixed frames, with bounded read and write backpressure. */
class FramedSocket {
  readonly socket: Socket;
  /** Aborted once the connection is gone, whatever the reason. */
  readonly gone = new AbortController();
  /** Resolves on the socket's close event. */
  readonly closed: Promise<void>;
  /** Whether the socket was opened half-open, read at construction. */
  readonly halfOpen: boolean;
  /** Longest one continuous pause may last before this side releases the connection; undefined is no deadline. */
  readonly pauseDeadlineMs: number | undefined;
  /**
   * Pauses begun; ended by the reader catching up (`recovered`, deadline cleared); ended by the
   * deadline (`expired`). A pause ended by discard, abort or close counts in neither. Times are measured.
   */
  readonly pauses = { begun: 0, recovered: 0, expired: 0, longestMs: 0 };
  /** How long the expired pause had lasted when its deadline released the connection. */
  expiredAfterMs: number | undefined;
  reason: CloseReason | undefined;
  /** Whether the peer's FIN arrived. Never set by a reset or by this side's own release. */
  finReceived = false;
  framesRead = 0;
  framesWritten = 0;
  #buffer = "";
  #frames: string[] = [];
  #eof = false;
  #ended = false;
  #discarding = false;
  #waiters: (() => void)[] = [];
  #pausedAt: number | undefined;
  #deadline: ReturnType<typeof setTimeout> | undefined;

  constructor(socket: Socket, pauseDeadlineMs?: number) {
    this.socket = socket;
    this.halfOpen = socket.allowHalfOpen;
    this.pauseDeadlineMs = pauseDeadlineMs;
    socket.setEncoding("utf8");
    socket.setNoDelay(true);
    socket.on("data", (chunk) => this.#data(chunk));
    socket.on("end", () => {
      this.finReceived = true;
      this.#eof = true;
      this.#wake();
    });
    // A reset or refused connection; "close" follows and carries the outcome.
    socket.on("error", (error) => {
      this.reason ??=
        error.code === "ECONNRESET" ? "peer-reset" : "socket-error";
    });
    this.closed = new Promise((resolve) => {
      socket.on("close", () => {
        this.reason ??= "closed";
        this.#unpause(false);
        this.#eof = true;
        this.gone.abort();
        this.#wake();
        resolve();
      });
    });
  }

  /**
   * Stop reading. While paused (and once Node's own buffer is full) nothing reads the socket, so a
   * peer's RST may go unseen until reading resumes. With a deadline, a pause that outlasts it
   * releases the connection instead: a bounded wait, never an unbounded read.
   */
  #pause(): void {
    this.socket.pause();
    if (this.#pausedAt !== undefined) return;
    this.#pausedAt = performance.now();
    this.pauses.begun++;
    if (this.pauseDeadlineMs !== undefined)
      this.#deadline = setTimeout(() => this.#expire(), this.pauseDeadlineMs);
  }

  #expire(): void {
    this.#deadline = undefined;
    if (this.#pausedAt === undefined) return;
    this.pauses.expired++;
    this.expiredAfterMs = performance.now() - this.#pausedAt;
    this.pauses.longestMs = Math.max(
      this.pauses.longestMs,
      this.expiredAfterMs,
    );
    this.#pausedAt = undefined;
    this.abort("pause-deadline");
  }

  /** End the current pause, if any, and clear its deadline. */
  #unpause(recovered: boolean): void {
    if (this.#deadline !== undefined) {
      clearTimeout(this.#deadline);
      this.#deadline = undefined;
    }
    if (this.#pausedAt === undefined) return;
    this.pauses.longestMs = Math.max(
      this.pauses.longestMs,
      performance.now() - this.#pausedAt,
    );
    this.#pausedAt = undefined;
    if (recovered) this.pauses.recovered++;
  }

  #data(chunk: string): void {
    if (this.#discarding) return;
    this.#buffer += chunk;
    for (;;) {
      const colon = this.#buffer.indexOf(":");
      if (colon < 0) {
        if (this.#buffer.length > MAX_HEADER) return this.#violate();
        break;
      }
      const header = this.#buffer.slice(0, colon);
      // The declared length is bounded before any of the frame is buffered as text to parse.
      if (
        header.length > MAX_HEADER ||
        !/^(?:0|[1-9][0-9]*)$/.test(header) ||
        Number(header) > MAX_FRAME_UNITS
      ) {
        return this.#violate();
      }
      const end = colon + 1 + Number(header);
      if (this.#buffer.length < end) break;
      this.#frames.push(this.#buffer.slice(colon + 1, end));
      this.#buffer = this.#buffer.slice(end);
    }
    if (this.#frames.length >= READ_CAPACITY) this.#pause();
    this.#wake();
  }

  /** Nothing after a malformed header can be delimited, so the connection ends. */
  #violate(): void {
    this.#buffer = "";
    this.abort("frame-violation");
  }

  #wake(): void {
    const waiters = this.#waiters;
    this.#waiters = [];
    for (const waiter of waiters) waiter();
  }

  #wait(signal: AbortSignal | undefined): Promise<void> {
    return new Promise((resolve) => {
      const done = (): void => {
        signal?.removeEventListener("abort", done);
        resolve();
      };
      this.#waiters.push(done);
      signal?.addEventListener("abort", done, { once: true });
    });
  }

  async read(signal?: AbortSignal): Promise<string | undefined> {
    for (;;) {
      const frame = this.#frames.shift();
      if (frame !== undefined) {
        this.framesRead++;
        if (this.#frames.length < READ_CAPACITY && !this.socket.destroyed) {
          this.#unpause(true);
          this.socket.resume();
        }
        return frame;
      }
      if (this.#eof || signal?.aborted) return undefined;
      await this.#wait(signal);
    }
  }

  /** Accepted once flushed to the kernel: the write callback is this carrier's backpressure. */
  write(frame: string): Promise<"accepted" | "closed"> {
    if (this.#ended || this.socket.destroyed || this.gone.signal.aborted)
      return Promise.resolve("closed");
    return new Promise((resolve) => {
      const onGone = (): void => resolve("closed");
      this.gone.signal.addEventListener("abort", onGone, { once: true });
      this.socket.write(framedText(frame), (error) => {
        this.gone.signal.removeEventListener("abort", onGone);
        if (error) {
          resolve("closed");
          return;
        }
        this.framesWritten++;
        resolve("accepted");
      });
    });
  }

  /** Orderly end of this side's output (FIN). */
  end(): void {
    if (this.#ended || this.socket.destroyed) return;
    this.#ended = true;
    this.socket.end();
  }

  /**
   * Nobody reads this end any more: drop what arrives and keep the socket flowing.
   * A paused socket would never emit "end", so the peer's FIN would go unobserved.
   */
  discard(): void {
    this.#discarding = true;
    this.#buffer = "";
    this.#frames = [];
    this.#unpause(false);
    if (!this.socket.destroyed) this.socket.resume();
  }

  /** Abandon the connection (RST): the peer observes loss, never an orderly end. */
  abort(reason: CloseReason = "local-abort"): void {
    this.reason ??= this.socket.destroyed ? "closed" : reason;
    this.#unpause(false);
    this.#frames = [];
    this.#eof = true;
    if (!this.socket.destroyed) {
      // Once this side's output has ended by `end()`, libuv refuses a reset with EINVAL and Node
      // then never closes the handle or emits "close". (Every socket here is half-open, so Node
      // never ends the output itself on the peer's FIN.) The peer has already seen this side's
      // FIN, so a plain close is the only release left.
      if (this.socket.writableEnded) {
        this.socket.destroy();
      } else {
        try {
          this.socket.resetAndDestroy();
        } catch {
          this.socket.destroy();
        }
      }
    }
    this.gone.abort();
    this.#wake();
  }
}

/** The delegate's side: one fresh TCP connection per attempt. */
function tcpConnect(port: number, clients: FramedSocket[]): Connect {
  return (signal) =>
    new Promise<FrameCarrier>((resolve, reject) => {
      const socket = dial({ host: "127.0.0.1", port, allowHalfOpen: true });
      const framed = new FramedSocket(socket);
      clients.push(framed);
      const onAbort = (): void => {
        framed.abort();
        reject(signal.reason);
      };
      signal.addEventListener("abort", onAbort, { once: true });
      socket.once("error", (error) => {
        signal.removeEventListener("abort", onAbort);
        reject(error);
      });
      socket.once("connect", () => {
        signal.removeEventListener("abort", onAbort);
        resolve({
          write: (frame) => framed.write(frame),
          end: () => framed.end(),
          read: (readSignal) => framed.read(readSignal),
          abort: () => framed.abort(),
        });
      });
    });
}

interface Session {
  readonly framed: FramedSocket;
  readonly served: Promise<void>;
}

/** A serving host on an ephemeral loopback port. */
class Host {
  readonly kind = new FixtureKind();
  readonly sessions: Session[] = [];
  /** Every frame the serving calls wrote, in order, whether or not a client still read it. */
  readonly written: string[] = [];
  readonly server: Server;
  /** Test hook, awaited after each accepted server write. */
  afterWrite: ((framed: FramedSocket) => Promise<void>) | undefined;
  /** Test hook, called after each frame the serving call reads. */
  afterRead: ((framed: FramedSocket) => void) | undefined;
  /** Test hook, awaited before each read by the serving call: a slow host reader. */
  beforeRead: (() => Promise<void>) | undefined;
  /** Connections the grace timer had to close. Every test requires zero. */
  rescues = 0;
  port = 0;

  /** Bounds each continuous pause of a served socket (see PAUSE_DEADLINE_MS). */
  readonly pauseDeadlineMs: number;

  constructor(pauseDeadlineMs = PAUSE_DEADLINE_MS) {
    this.pauseDeadlineMs = pauseDeadlineMs;
    const invoker = new DefaultOperationInvoker(this.kind);
    this.server = createServer({ allowHalfOpen: true }, (socket) => {
      const framed = new FramedSocket(socket, pauseDeadlineMs);
      const end: FrameServerEnd = {
        read: async () => {
          await this.beforeRead?.();
          const frame = await framed.read();
          if (frame !== undefined) this.afterRead?.(framed);
          return frame;
        },
        write: async (frame) => {
          this.written.push(frame);
          const result = await framed.write(frame);
          if (result === "accepted") await this.afterWrite?.(framed);
          return result;
        },
        end: () => framed.end(),
        // The connection's loss or reset cancels the served attempt.
        signal: framed.gone.signal,
      };
      const served = serveOperationInvoker(invoker, end, HOST).finally(() => {
        // The serving call reads nothing more (late input is dropped), but the client's FIN or RST must still be seen.
        framed.discard();
        // Bounded: a client that never closes its side loses the connection after the grace period.
        // Counted, because an orderly exchange must never need it.
        const timer = setTimeout(() => {
          this.rescues++;
          framed.abort();
        }, BOUND_MS / 2);
        unref(timer);
        void framed.closed.then(() => clearTimeout(timer));
      });
      this.sessions.push({ framed, served });
    });
  }

  /** Connections released by the pause deadline: a local resource decision, never a grace rescue. */
  get deadlineReleases(): number {
    return this.sessions.reduce(
      (sum, session) => sum + session.framed.pauses.expired,
      0,
    );
  }

  listen(): Promise<void> {
    return new Promise((resolve) => {
      this.server.listen(0, "127.0.0.1", () => {
        const address = this.server.address();
        this.port =
          typeof address === "object" && address !== null ? address.port : 0;
        resolve();
      });
    });
  }
}

/**
 * Run `body` against a fresh host, then prove every connection, serve call and provider finished in
 * bounded time, every socket was half-open, and no connection needed the host's grace timer. `body`
 * returns how many connections it expects the pause deadline to have released (none if it returns nothing).
 */
async function withHost(
  body: (
    host: Host,
    remote: RemoteOperationInvoker,
    clients: FramedSocket[],
  ) => Promise<number | void>,
): Promise<void> {
  const host = new Host();
  await host.listen();
  const clients: FramedSocket[] = [];
  const remote = new RemoteOperationInvoker({
    connect: tcpConnect(host.port, clients),
  });
  try {
    const expected = await body(host, remote, clients);
    const deadlines = typeof expected === "number" ? expected : 0;
    const sockets = [
      ...clients,
      ...host.sessions.map((session) => session.framed),
    ];
    assert(
      sockets.every((framed) => framed.halfOpen),
      "every socket on both sides allows half-open",
    );
    await within(
      Promise.all(host.sessions.map((session) => session.served)),
      "every serving call resolved",
    );
    await within(
      Promise.all(sockets.map((framed) => framed.closed)),
      "every socket closed",
    );
    equal(host.rescues, 0, "every connection closed without the grace timer");
    equal(
      host.deadlineReleases,
      deadlines,
      "the pause deadline released exactly the connections the test expects",
    );
    await until(() => host.kind.live === 0, "every served provider released");
  } finally {
    for (const framed of [
      ...clients,
      ...host.sessions.map((session) => session.framed),
    ])
      framed.abort();
    await within(
      new Promise<void>((resolve) => host.server.close(() => resolve())),
      "server closed",
    );
  }
}

/** A raw half-open client that writes frames itself, so a test chooses FIN or RST directly. */
async function dialRaw(
  port: number,
  clients: FramedSocket[],
): Promise<FramedSocket> {
  const socket = dial({ host: "127.0.0.1", port, allowHalfOpen: true });
  const raw = new FramedSocket(socket);
  clients.push(raw);
  await within(
    new Promise<void>((resolve, reject) => {
      socket.once("connect", resolve);
      socket.once("error", reject);
    }),
    "connected",
  );
  return raw;
}

/** Every remaining frame until the peer's FIN or loss, each read bounded. */
async function readRest(framed: FramedSocket): Promise<string[]> {
  const frames: string[] = [];
  for (
    let frame = await within(framed.read(), "a frame or the end");
    frame !== undefined;
    frame = await within(framed.read(), "a frame or the end")
  ) {
    frames.push(frame);
  }
  return frames;
}

const openFrame = (operation: string): string =>
  `{"kind":"open","input":{"interface":${DOCUMENT_TEXT},"operation":${JSON.stringify(operation)}}}`;
const inputFrame = (value: number): string =>
  `{"kind":"input","value":${value}}`;
/** An input frame whose string value is `units` ASCII characters. */
const paddedInputFrame = (units: number): string =>
  `{"kind":"input","value":"${"x".repeat(units)}"}`;

/** `transcript`, also counting the inputs the local attempt accepted. */
async function exchange(
  call: Invocation,
  inputs: readonly string[],
): Promise<{ events: string[]; accepted: number }> {
  let accepted = 0;
  const sending = (async () => {
    for (const text of inputs) {
      if ((await call.input.send(Json.of(text))) !== "accepted") break;
      accepted++;
    }
    call.input.close();
  })();
  const events: string[] = [];
  for (
    let frame = await call.output.next();
    frame !== undefined;
    frame = await call.output.next()
  ) {
    if (frame.binding !== undefined) events.push(`binding:${frame.binding}`);
    events.push(describe(frame.event));
  }
  await sending;
  return { events, accepted };
}

/** [written, unwritten, undelivered], all fixed at settlement. */
function inputEvidence(call: Invocation): (number | undefined)[] {
  const evidence = call.control.diagnostic() as RemoteInputEvidence;
  return [
    evidence.written,
    evidence.unwritten,
    call.control.undeliveredInputs(),
  ];
}

test("[tcp] success: exact values both ways, a long stream, a late error and a challenge, one connection each", () =>
  withHost(async (host, remote, clients) => {
    const exact = [
      "9007199254740993",
      "1.0e+2",
      "-0",
      '"\\u00e9\\ud83d\\ude00"',
      '"é😀"',
      '{"b":[],\n "a":1}',
    ];
    const echo = invoke(remote, request(op("echo")));
    equal(
      await transcript(echo, exact),
      [
        "binding:echo.b",
        ...exact.map((value) => `output:${value}`),
        "complete",
      ],
      "echo",
    );
    const evidence = echo.control.diagnostic() as RemoteInputEvidence;
    assert(Object.isFrozen(evidence), "evidence fixed at settlement");
    equal(
      [evidence.written, evidence.unwritten, echo.control.undeliveredInputs()],
      [exact.length, 0, 0],
      "every value written",
    );

    const flood = invoke(remote, request(op("flood")));
    equal(
      await transcript(flood),
      [
        "binding:flood.b",
        ...range(1000).map((value) => `output:${value}`),
        "complete",
      ],
      "long stream",
    );

    const late = invoke(remote, request(op("output-error")));
    equal(
      await transcript(late),
      ["binding:output-error.b", "output:1", "error:custom.failed:null"],
      "late error keeps the prefix",
    );

    const challenge = invoke(remote, request(op("challenge")));
    equal(
      await transcript(challenge, ["1"]),
      ["binding:challenge.b", `error:CONTEXT_REQUIRED:${CHALLENGE_TEXT}`],
      "challenge, not replayed",
    );

    equal(
      [clients.length, host.sessions.length, host.kind.calls],
      [4, 4, 4],
      "one connection and one provider call per attempt",
    );
    equal(
      host.kind.effects,
      exact.length + 1000,
      "no effect before the challenge",
    );
  }));

test("[tcp] cancellation resets the connection, which cancels and releases the served attempt", () =>
  withHost(async (host, remote) => {
    const call = invoke(remote, request(op("park")));
    const reading = call.output.next();
    await until(() => host.kind.live === 1, "the served attempt is running");
    call.control.cancel();
    const frame = await reading;
    equal(
      frame === undefined ? undefined : describe(frame.event),
      "error:ERR_CANCELLED",
      "local cancel terminal",
    );
    const session = host.sessions[0];
    assert(session !== undefined, "one session");
    await within(session.served, "the serving host finished");
    await until(() => host.kind.live === 0, "the served provider released");
    equal(
      [session.framed.framesRead, session.framed.framesWritten],
      [1, 0],
      "only the open frame crossed: there is no cancel frame",
    );
  }));

test("[tcp] late loss after output is ERR_TRANSPORT_CLOSED with local evidence and no reconnect", () =>
  withHost(async (host, remote, clients) => {
    // The host writes three frames, waits until the client has read them, then drops the connection.
    host.afterWrite = async (framed) => {
      if (framed.framesWritten < 3) return;
      await until(
        () => (clients[0]?.framesRead ?? 0) >= 3,
        "the client read the prefix",
      );
      framed.socket.destroy();
    };
    const call = invoke(remote, request(op("server")));
    equal(
      await transcript(call),
      [
        "binding:server.b",
        "input-closed",
        "output:0",
        "output:1",
        "error:ERR_TRANSPORT_CLOSED",
      ],
      "prefix, then loss",
    );
    equal(
      call.control.boundaryFailure()?.kind,
      "outer-transport-loss",
      "lost at this hop",
    );
    equal([clients.length, host.kind.calls], [1, 1], "never replayed");
    await until(
      () => host.kind.live === 0,
      "the served provider released by the loss",
    );
  }));

test("[tcp] an oversized frame header ends the connection within the bound and starts no work", () =>
  withHost(async (host, _remote, clients) => {
    const raw = await dialRaw(host.port, clients);
    raw.socket.write(`${MAX_FRAME_UNITS + 1}:{`);
    await within(raw.closed, "the host dropped the connection");
    equal(host.kind.calls, 0, "no attempt started");
  }));

test("[tcp] abort right after end still closes the socket, and nothing crosses it afterwards", () =>
  withHost(async (host, _remote, clients) => {
    // The release order RemoteOperationInvoker uses after a terminal: FIN, then abort, in one turn.
    const raw = await dialRaw(host.port, clients);
    raw.end();
    raw.abort();
    await within(raw.closed, "the ended, then aborted, socket closed");
    equal(await raw.write("{}"), "closed", "no write after release");
    equal(await raw.read(), undefined, "no read after release");
    equal(
      [raw.framesRead, raw.framesWritten, host.kind.calls],
      [0, 0, 0],
      "no frame counted and no attempt started",
    );
  }));

test("[tcp] count and early-close with inputs: exact transcripts and exact local input evidence", () =>
  withHost(async (host, remote, clients) => {
    const count = invoke(remote, request(op("count")));
    const counted = await exchange(count, range(37));
    equal(
      counted.events,
      ["binding:count.b", "output:37", "complete"],
      "37 inputs, one output",
    );
    // The output follows the close frame, which the delegate writes only after its last input write was accepted.
    equal(
      [counted.accepted, ...inputEvidence(count)],
      [37, 37, 0, 0],
      "every accepted value was written to this carrier",
    );

    const none = invoke(remote, request(op("count")));
    const zero = await exchange(none, []);
    equal(
      zero.events,
      ["binding:count.b", "output:0", "complete"],
      "zero inputs",
    );
    equal(
      [zero.accepted, ...inputEvidence(none)],
      [0, 0, 0, 0],
      "nothing accepted, nothing written",
    );

    // The provider closes input first. How many values are accepted locally and written before the
    // closure crosses back depends on timing; the host drops late input (serving policy). Only the
    // accounting is exact: no accepted value is uncounted or counted twice.
    const early = invoke(remote, request(op("early-close")));
    const closedEarly = await exchange(early, ["1", "2", "3"]);
    equal(
      closedEarly.events,
      ["binding:early-close.b", "input-closed", "output:7", "complete"],
      "the closure at its position",
    );
    const [written = -1, unwritten = -1, undelivered = -1] =
      inputEvidence(early);
    equal(
      written + unwritten + undelivered,
      closedEarly.accepted,
      "accepted = written + unwritten + undelivered",
    );
    assert(
      closedEarly.accepted >= 1 && closedEarly.accepted <= 3,
      `accepted ${closedEarly.accepted} of 3`,
    );
    equal(
      await early.input.send(Json.of("4")),
      "closed",
      "nothing is accepted after the closure",
    );

    equal(
      [clients.length, host.sessions.length, host.kind.calls],
      [3, 3, 3],
      "one connection and one provider call per attempt",
    );
  }));

test("[tcp] a close frame completes input and the host keeps delivering after the FIN; a FIN without one is transport loss and an RST cancels", () =>
  withHost(async (host, _remote, clients) => {
    // Two values echoed, then a close frame and a FIN. The host reads the close frame only once it has
    // seen that FIN, so the completion can only be written after it.
    host.beforeRead = async () => {
      const framed = host.sessions[0]?.framed;
      if (framed?.framesRead === 3)
        await until(() => framed.finReceived, "the host saw the first FIN");
    };
    const echo = await dialRaw(host.port, clients);
    for (const frame of [openFrame("echo"), inputFrame(1), inputFrame(2)])
      equal(await echo.write(frame), "accepted", "written");
    equal(
      [
        await within(echo.read(), "first output"),
        await within(echo.read(), "second output"),
      ],
      [
        '{"kind":"output","binding":"echo.b","value":1}',
        '{"kind":"output","value":2}',
      ],
      "outputs before the FIN",
    );
    equal(await echo.write(CLOSE_FRAME), "accepted", "written");
    echo.end();
    equal(
      await readRest(echo),
      ['{"kind":"complete"}'],
      "the host still writes after the FIN",
    );

    // The same exchange with a FIN and no close frame: the input broke off, so the attempt does not complete.
    const cut = await dialRaw(host.port, clients);
    for (const frame of [openFrame("echo"), inputFrame(1), inputFrame(2)])
      equal(await cut.write(frame), "accepted", "written");
    cut.end();
    equal(
      await readRest(cut),
      [
        '{"kind":"output","binding":"echo.b","value":1}',
        '{"kind":"output","value":2}',
        '{"kind":"error","error":{"code":"ERR_TRANSPORT_CLOSED"}}',
      ],
      "delivered outputs stand, and the terminal reports the loss",
    );

    // A provider that acts on its whole input computes nothing from the values read before the FIN.
    const count = await dialRaw(host.port, clients);
    for (const frame of [
      openFrame("count"),
      inputFrame(1),
      inputFrame(2),
      inputFrame(3),
    ])
      equal(await count.write(frame), "accepted", "written");
    count.end();
    equal(
      await readRest(count),
      [
        '{"kind":"error","binding":"count.b","error":{"code":"ERR_TRANSPORT_CLOSED"}}',
      ],
      "no output from input that broke off",
    );

    // The same point with an RST instead: the served attempt is cancelled and nothing is written.
    const reset = await dialRaw(host.port, clients);
    for (const frame of [
      openFrame("count"),
      inputFrame(1),
      inputFrame(2),
      inputFrame(3),
    ])
      equal(await reset.write(frame), "accepted", "written");
    await until(
      () => host.sessions.length === 4,
      "the host accepted the fourth connection",
    );
    const [echoSession, cutSession, countSession, resetSession] = host.sessions;
    assert(
      echoSession !== undefined &&
        cutSession !== undefined &&
        countSession !== undefined &&
        resetSession !== undefined,
      "four sessions",
    );
    await until(
      () => resetSession.framed.framesRead === 4 && host.kind.live === 1,
      "the host read every input and the provider is waiting",
    );
    reset.abort();
    await within(resetSession.served, "the serving call ended on the reset");
    await until(
      () => host.kind.live === 0,
      "the reset released the served provider",
    );

    equal(
      [echoSession.framed.framesRead, echoSession.framed.framesWritten],
      [4, 3],
      "echo: open, two inputs and close in; two outputs and the completion out",
    );
    equal(
      [cutSession.framed.framesRead, cutSession.framed.framesWritten],
      [3, 3],
      "echo without close: two outputs and the loss out",
    );
    equal(
      [countSession.framed.framesRead, countSession.framed.framesWritten],
      [4, 1],
      "count without close: only the loss out",
    );
    equal(
      [resetSession.framed.framesRead, resetSession.framed.framesWritten],
      [4, 0],
      "count with RST: no output and no terminal out",
    );
    equal(
      host.kind.calls,
      4,
      "one provider call per connection, none replayed",
    );
    // A reading host observes each directly: a FIN is an "end" before an orderly close, an RST an ECONNRESET.
    await within(
      Promise.all(
        [echoSession, cutSession, countSession, resetSession].map(
          ({ framed }) => framed.closed,
        ),
      ),
      "the four host sockets closed",
    );
    equal(
      [echoSession, cutSession, countSession, resetSession].map(
        ({ framed }) => [framed.reason, framed.finReceived],
      ),
      [
        ["closed", true],
        ["closed", true],
        ["closed", true],
        ["peer-reset", false],
      ],
      "FIN seen as an orderly end, RST as an observed reset; neither as the other",
    );
  }));

test("[tcp] a client process killed after one value never completes its input", () =>
  withHost(async (host) => {
    // The client is another process, so the operating system closes its socket, not this file.
    const client = spawn(
      execPath(),
      [
        "-e",
        `const socket = require("node:net").connect(Number(process.argv[1]), "127.0.0.1", () => socket.write(process.argv[2]));
         setInterval(() => undefined, 1000);`,
        String(host.port),
        [openFrame("count"), inputFrame(1)].map(framedText).join(""),
      ],
      { stdio: "ignore" },
    );
    try {
      const exited = new Promise<string | null>((resolve) =>
        client.once("exit", (_code, signal) => resolve(signal)),
      );
      await until(
        () => host.sessions[0]?.framed.framesRead === 2 && host.kind.live === 1,
        "the host read the value and the provider waits for more input",
        PROCESS_MS,
      );
      const session = host.sessions[0];
      assert(session !== undefined, "one session");
      client.kill("SIGKILL");
      equal(
        await within(exited, "the client process died"),
        "SIGKILL",
        "killed, not finished",
      );
      await within(session.served, "the serving call ended");
      // A dead peer usually looks like an orderly end. A system that resets the connection instead
      // cancels the attempt, and then nothing is written.
      equal(
        host.written,
        session.framed.finReceived
          ? [
              '{"kind":"error","binding":"count.b","error":{"code":"ERR_TRANSPORT_CLOSED"}}',
            ]
          : [],
        "no output and no completion from input that broke off",
      );
    } finally {
      client.kill("SIGKILL");
    }
  }));

/** Serve one HTTP request whose body carries one frame per line, and return every frame written for it. */
async function serveHttp(
  request: IncomingMessage,
  response: ServerResponse,
): Promise<string[]> {
  const inbound: string[] = [];
  const written: string[] = [];
  let partial = "";
  let over = false;
  let wake = (): void => undefined;
  const finish = (): void => {
    // Only the end of a complete request shows that the caller finished. An aborted one also ends.
    // A last line without its newline is a frame cut off, so even a complete request then broke off.
    if (!over && request.complete && partial === "") inbound.push(CLOSE_FRAME);
    over = true;
    wake();
  };
  request.setEncoding("utf8");
  request.on("data", (chunk) => {
    const lines = (partial + chunk).split("\n");
    partial = lines.pop() ?? "";
    inbound.push(...lines);
    wake();
  });
  request.on("end", finish);
  request.on("error", finish);
  response.on("error", () => undefined);
  await serveOperationInvoker(
    new DefaultOperationInvoker(new FixtureKind()),
    {
      read: async () => {
        while (inbound.length === 0 && !over)
          await new Promise<void>((resolve) => (wake = resolve));
        return inbound.shift();
      },
      write: async (frame) => {
        written.push(frame);
        response.write(`${frame}\n`);
        return "accepted";
      },
      end: () => response.end(),
      signal: new AbortController().signal,
    },
    HOST,
  );
  return written;
}

test("[http] a carrier returns a close frame at the end of a complete request; an aborted request or a cut line never completes its input", async () => {
  let served = (_written: Promise<string[]>): void => undefined;
  const server = createHttpServer((request, response) =>
    served(serveHttp(request, response)),
  );
  await new Promise<void>((resolve) =>
    server.listen(0, "127.0.0.1", () => resolve()),
  );
  const address = server.address();
  assert(typeof address === "object" && address !== null, "listening");
  const lines = [openFrame("count").replaceAll("\n", " "), inputFrame(1)];
  const chunk = (text: string): string =>
    `${new TextEncoder().encode(text).length.toString(16)}\r\n${text}\r\n`;
  const body = chunk(lines.map((line) => `${line}\n`).join(""));
  // Every client sends the same two frames first, never a close frame, and ends with the same FIN.
  const exchangeEnding = async (ending: string): Promise<string[]> => {
    const written = new Promise<string[]>((resolve, reject) => {
      served = (frames) => void frames.then(resolve, reject);
    });
    const socket = dial({
      host: "127.0.0.1",
      port: address.port,
      allowHalfOpen: true,
    });
    socket.on("error", () => undefined);
    try {
      socket.resume();
      socket.write(
        `POST / HTTP/1.1\r\nHost: test\r\nTransfer-Encoding: chunked\r\n\r\n${body}${ending}`,
      );
      socket.end();
      return await within(written, "the serving call ended");
    } finally {
      socket.destroy();
    }
  };
  try {
    equal(
      await exchangeEnding("0\r\n\r\n"),
      [
        '{"kind":"output","binding":"count.b","value":1}',
        '{"kind":"complete"}',
      ],
      "the last chunk marks a finished request, so its input is complete",
    );
    equal(
      await exchangeEnding(""),
      [
        '{"kind":"error","binding":"count.b","error":{"code":"ERR_TRANSPORT_CLOSED"}}',
      ],
      "without the last chunk the same FIN leaves input broken off",
    );
    equal(
      await exchangeEnding(`${chunk(inputFrame(2))}0\r\n\r\n`),
      [
        '{"kind":"error","binding":"count.b","error":{"code":"ERR_TRANSPORT_CLOSED"}}',
      ],
      "a complete request whose last line has no newline leaves input broken off",
    );
  } finally {
    await within(
      new Promise<void>((resolve) => server.close(() => resolve())),
      "HTTP server closed",
    );
  }
});

test("[tcp] loss after sending inputs is ERR_TRANSPORT_CLOSED with exact write evidence and no replay", () =>
  withHost(async (host, remote, clients) => {
    const inputs = range(5);
    // The host drops the connection right after reading the open frame and every input. Input stays
    // open, so count has not answered: the remote outcome is unknown to the caller.
    host.afterRead = (framed) => {
      if (framed.framesRead === 1 + inputs.length) framed.socket.destroy();
    };
    const call = invoke(remote, request(op("count")));
    // A pending read drives the delegate, which writes each value as it receives it.
    const reading = call.output.next();
    for (const value of inputs)
      equal(
        await call.input.send(Json.of(value)),
        "accepted",
        `input ${value} accepted locally`,
      );
    const frame = await within(reading, "the loss settled the attempt");
    equal(
      frame === undefined
        ? undefined
        : [frame.binding ?? null, describe(frame.event)],
      [null, "error:ERR_TRANSPORT_CLOSED"],
      "lost before any frame, so no binding is claimed",
    );
    equal(
      call.control.boundaryFailure()?.kind,
      "outer-transport-loss",
      "lost at this hop",
    );
    // `written` is carrier acceptance (flushed to the kernel), not delivery: the host read these frames,
    // but whether its provider received each value is not observable to the caller.
    equal(
      inputEvidence(call),
      [5, 0, 0],
      "five written, none unwritten, none left undelivered locally",
    );
    const session = host.sessions[0];
    assert(session !== undefined, "one session");
    equal(
      session.framed.framesRead,
      1 + inputs.length,
      "the host read exactly the open frame and those inputs",
    );
    equal(
      await call.input.send(Json.of("5")),
      "closed",
      "nothing is accepted after the loss",
    );
    equal(await call.output.next(), undefined, "exhausted");
    await until(
      () => host.kind.live === 0,
      "the served provider released by the loss",
    );
    equal(
      [clients.length, host.sessions.length, host.kind.calls],
      [1, 1, 1],
      "never reconnected or replayed",
    );
  }));

test("[tcp] backpressure: an RST to a host that stopped reading may go unseen; the host's pause deadline still releases the connection and the parked attempt", () =>
  withHost(async (host, _remote, clients) => {
    // park never receives, so the host's input queue (capacity 1) holds input 0, its send of input 1
    // waits, and inputs 2..5 fill the parsed-frame buffer (READ_CAPACITY), which pauses the socket.
    // Every wait is bounded; on failure withHost aborts both sockets, which closes a paused one too.
    const raw = await dialRaw(host.port, clients);
    for (const frame of [
      openFrame("park"),
      ...range(6).map((value) => inputFrame(Number(value))),
    ]) {
      equal(
        await within(raw.write(frame), "a small frame flushed"),
        "accepted",
        "written",
      );
    }
    await until(
      () => host.sessions.length === 1,
      "the host accepted the connection",
    );
    const session = host.sessions[0];
    assert(session !== undefined, "one session");
    const hostSocket = session.framed.socket;
    await until(
      () =>
        session.framed.framesRead === 3 &&
        hostSocket.isPaused() &&
        host.kind.live === 1,
      "the host read the open frame and two inputs, then paused with the provider parked",
    );
    // A paused stream still reads the socket up to its high-water mark. Inputs 6 and 7 together exceed it,
    // so Node stops reading, and only a host that still watches the socket can see the reset below.
    const units = Math.ceil(hostSocket.readableHighWaterMark / 2);
    for (let i = 0; i < 2; i++)
      equal(
        await within(
          raw.write(paddedInputFrame(units)),
          "a large frame flushed",
        ),
        "accepted",
        "written",
      );
    await until(
      () => hostSocket.readableLength >= hostSocket.readableHighWaterMark,
      "the paused host buffered up to its high-water mark",
    );
    equal(
      [
        session.framed.framesRead,
        hostSocket.isPaused(),
        host.kind.live,
        session.framed.pauses.expired,
        session.framed.reason,
      ],
      [3, true, 1, 0, undefined],
      "still paused, nothing more read, the provider parked, the deadline not yet due: the reset below is sent while paused",
    );

    raw.abort();
    await within(raw.closed, "the client socket closed");
    // Nothing reads the paused socket, so whether the host sees this reset is up to the platform.
    // Cleanup must not depend on it: the deadline bounds it either way, measured from the pause.
    await within(
      session.served,
      "the serving call ended within the pause deadline",
      host.pauseDeadlineMs + BOUND_MS / 2,
    );
    await until(
      () => host.kind.live === 0,
      "the parked provider released",
      BOUND_MS / 2,
    );
    const { reason, pauses, expiredAfterMs } = session.framed;
    if (reason === "pause-deadline") {
      equal(
        pauses.expired,
        1,
        "released by the deadline, not by an observed reset",
      );
      assert(
        expiredAfterMs !== undefined &&
          expiredAfterMs >= host.pauseDeadlineMs - TIMER_SLACK_MS,
        `the deadline fired after ${expiredAfterMs} ms of pause, not before its ${host.pauseDeadlineMs} ms`,
      );
    } else {
      equal(
        [reason, pauses.expired],
        ["peer-reset", 0],
        "otherwise the reset was observed, and the deadline never fired",
      );
    }
    equal(session.framed.finReceived, false, "never mistaken for a FIN");
    equal(
      [session.framed.framesRead, session.framed.framesWritten],
      [3, 0],
      "no input read after the pause, and no output or terminal written",
    );
    equal(
      [clients.length, host.sessions.length, host.kind.calls],
      [1, 1, 1],
      "one connection and one provider call",
    );
    return pauses.expired;
  }));

test("[tcp] a host reader that falls behind and catches up before the pause deadline clears it, and the exchange completes", () =>
  withHost(async (host, _remote, clients) => {
    // The serving call reads nothing until the gate opens, so the host parses frames until it pauses.
    let open = (): void => undefined;
    const gate = new Promise<void>((resolve) => {
      open = resolve;
    });
    host.beforeRead = () => gate;
    const raw = await dialRaw(host.port, clients);
    for (const frame of [
      openFrame("count"),
      ...range(6).map((value) => inputFrame(Number(value))),
      CLOSE_FRAME,
    ]) {
      equal(
        await within(raw.write(frame), "a small frame flushed"),
        "accepted",
        "written",
      );
    }
    raw.end();
    await until(
      () => host.sessions.length === 1,
      "the host accepted the connection",
    );
    const session = host.sessions[0];
    assert(session !== undefined, "one session");
    await until(
      () =>
        session.framed.socket.isPaused() && session.framed.pauses.begun === 1,
      "the host paused with its deadline running",
    );
    // Held well inside the deadline, so this pause can only end by the reader catching up.
    const held = host.pauseDeadlineMs / 4;
    await delay(held);
    equal(
      [
        session.framed.framesRead,
        session.framed.pauses.expired,
        session.framed.reason,
      ],
      [0, 0, undefined],
      "nothing read yet, the deadline not fired",
    );
    open();
    equal(
      await readRest(raw),
      [
        '{"kind":"output","binding":"count.b","value":6}',
        '{"kind":"complete"}',
      ],
      "every input counted",
    );
    const { pauses } = session.framed;
    assert(
      pauses.begun >= 1 &&
        pauses.recovered === pauses.begun &&
        pauses.expired === 0,
      `every pause recovered and its timer was cleared: ${JSON.stringify(pauses)}`,
    );
    assert(
      pauses.longestMs >= held - TIMER_SLACK_MS &&
        pauses.longestMs < host.pauseDeadlineMs,
      `the measured pause of ${pauses.longestMs} ms lay between the ${held} ms hold and the ${host.pauseDeadlineMs} ms deadline`,
    );
    equal(session.framed.framesRead, 8, "open, six inputs and close");
    await within(session.framed.closed, "the host socket closed");
    equal(
      [session.framed.reason, session.framed.finReceived],
      ["closed", true],
      "an orderly close after the peer's FIN",
    );
  }));

test("[tcp] a live peer stalled behind a parked attempt is released only by the pause deadline, which the caller sees as loss; an unpaused parked attempt is never timed out", () =>
  withHost(async (host, remote, clients) => {
    // Control: a parked attempt that sends nothing pauses no socket, so nothing ends it but the caller.
    const idle = invoke(remote, request(op("park")));
    const idleRead = idle.output.next();
    await until(() => host.kind.live === 1, "the idle attempt is running");
    await delay(host.pauseDeadlineMs + 100);
    equal(
      [
        host.kind.live,
        host.sessions[0]?.framed.pauses.begun,
        host.deadlineReleases,
      ],
      [1, 0, 0],
      "still running past the deadline: no blanket timeout",
    );
    idle.control.cancel();
    const idleFrame = await idleRead;
    equal(
      idleFrame === undefined ? undefined : describe(idleFrame.event),
      "error:ERR_CANCELLED",
      "ended by the caller alone",
    );
    await until(() => host.kind.live === 0, "the idle provider released");

    // The same parked operation, now sent six inputs by a delegate that stays connected and never resets:
    // the host reads three frames and pauses, as in the reset test, with nobody to end the exchange.
    const stalled = invoke(remote, request(op("park")));
    const reading = stalled.output.next();
    for (const value of range(6))
      equal(
        await within(stalled.input.send(Json.of(value)), "accepted locally"),
        "accepted",
        `input ${value}`,
      );
    await until(
      () => host.sessions.length === 2,
      "the host accepted the second connection",
    );
    const session = host.sessions[1];
    assert(session !== undefined, "two sessions");
    await until(
      () =>
        session.framed.pauses.begun === 1 && session.framed.socket.isPaused(),
      "the host paused behind the parked attempt",
    );
    equal(
      [session.framed.framesRead, session.framed.reason, clients[1]?.reason],
      [3, undefined, undefined],
      "both ends still connected",
    );

    const frame = await within(
      reading,
      "the deadline ended the exchange",
      host.pauseDeadlineMs + BOUND_MS / 2,
    );
    equal(
      frame === undefined
        ? undefined
        : [frame.binding ?? null, describe(frame.event)],
      [null, "error:ERR_TRANSPORT_CLOSED"],
      "loss before any frame: no binding, no cancellation, no made-up terminal",
    );
    equal(
      stalled.control.boundaryFailure()?.kind,
      "outer-transport-loss",
      "lost at this hop",
    );
    equal(
      inputEvidence(stalled),
      [6, 0, 0],
      "six written to the carrier; their delivery stays unknown",
    );
    equal(
      [
        session.framed.reason,
        session.framed.pauses.expired,
        session.framed.framesWritten,
      ],
      ["pause-deadline", 1, 0],
      "released by the host's own deadline, with no frame written",
    );
    assert(
      session.framed.expiredAfterMs !== undefined &&
        session.framed.expiredAfterMs >= host.pauseDeadlineMs - TIMER_SLACK_MS,
      `the deadline fired after ${session.framed.expiredAfterMs} ms of pause, not before its ${host.pauseDeadlineMs} ms`,
    );
    const client = clients[1];
    assert(client !== undefined, "two client connections");
    await within(client.closed, "the delegate's socket closed");
    equal(
      [client.reason, client.finReceived],
      ["peer-reset", false],
      "the delegate saw the host's reset, not a FIN",
    );
    await until(() => host.kind.live === 0, "the parked provider released");
    equal(
      [clients.length, host.sessions.length, host.kind.calls],
      [2, 2, 2],
      "one connection and one provider call each, none replayed",
    );
    return 1;
  }));

// Bounded cleanup: if any handle outlives the run, this unref'd watchdog fails the process instead of hanging.
const watchdog = setTimeout(() => {
  console.error("FAIL tcp-loopback: handles still open after the run");
  nodeProcess?.exit?.(1);
}, 30_000);
unref(watchdog);

const results = await run(nodeProcess?.argv?.[2]);
console.log(report(results));
if (nodeProcess !== undefined)
  nodeProcess.exitCode =
    results.every((r) => r.ok) && results.length > 0 ? 0 : 1;
