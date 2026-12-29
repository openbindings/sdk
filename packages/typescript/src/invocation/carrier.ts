/**
 * Outer exchange carrying invokeOperation frames as exact JSON texts. This is
 * not a new wire protocol: a carrier is whatever realizes the remote's binding
 * of the operation-invoker interface (a WebSocket, a streamed fetch body, a
 * MessagePort, a process pipe). Carrier credentials stay in carrier configuration.
 */

/** The delegate (client) side of one exchange. */
export interface FrameCarrier {
  /**
   * Write one outer input frame. Resolves on carrier acceptance, never remote delivery.
   * Resolve `"closed"` only when the exchange no longer takes input: the delegate then
   * stops writing (the value counts as unwritten) but keeps reading output. Reject when
   * this frame cannot be carried while the exchange stays open, for example because it is
   * larger than the carrier can frame: a silent `"closed"` would drop the value and leave
   * the remote waiting for input. The delegate treats a rejection as outer loss, keeps the
   * cause in `RemoteInputEvidence.cause` and releases the exchange.
   */
  write(frame: string, signal?: AbortSignal): Promise<"accepted" | "closed">;
  /** End the outer input stream. Distinct from cancellation. */
  end(): void;
  /**
   * Next outer output frame, or undefined once the exchange ended. Reject only when the
   * carrier itself failed. Before a terminal frame, either is outer loss: the delegate
   * reports ERR_TRANSPORT_CLOSED, keeps a rejection's cause in `RemoteInputEvidence.cause`
   * and does not reconnect. A read never signals cancellation: the caller's cancellation
   * is local, the delegate aborts `signal` and calls `abort()`, and whatever a read does
   * after that is ignored.
   */
  read(signal?: AbortSignal): Promise<string | undefined>;
  /**
   * End the whole exchange and release its resources. Before a terminal frame
   * this is the only cancellation signal (there is no cancel frame); after one
   * it only releases, because the remote outcome is already decided.
   */
  abort(): void;
}

/** The serving side of one exchange, adapted from a host connection. */
export interface FrameServerEnd {
  /**
   * Next inbound input frame, or undefined once the inbound stream or the exchange ended. A
   * `close` frame completes the caller's input. Undefined does not: a dead peer's TCP connection
   * or pipe can end exactly like a finished one, so input still open then has broken off. When
   * the end itself shows that the caller finished, as the end of a complete HTTP request does
   * and an aborted one does not, return `{"kind":"close"}` there. Reject when the carrier failed
   * to deliver input. The adapter treats a rejection, and undefined while input is open and
   * `signal` is not aborted, as transport loss: it settles its attempt ERR_TRANSPORT_CLOSED and
   * writes that terminal if the exchange still takes output. That is distinct from the caller's
   * cancellation (see `signal`).
   */
  read(): Promise<string | undefined>;
  /**
   * Write one output frame. Resolves on carrier acceptance, never remote delivery.
   * Resolve `"closed"` when the exchange no longer takes output. Reject when this frame
   * cannot be carried (for example, too large). The serving adapter treats both as the
   * end of the exchange and abandons its attempt, but only a rejection says the frame
   * itself was the problem.
   */
  write(frame: string): Promise<"accepted" | "closed">;
  /** End the outbound stream. Called once when the adapter is done with the exchange. */
  end(): void;
  /**
   * Aborted when the exchange is gone: the connection was lost, or the caller ended it and
   * nobody is left to answer. The adapter cancels the served attempt (there is no cancel frame)
   * and reads and writes nothing more. The host owns it: nothing else aborts it. Do not abort
   * it for a caller that cancels and can still read the answer: it would get no ERR_CANCELLED.
   * Pass the served invoker a signal of your own instead, as the README's
   * "Cancellation and release" shows.
   */
  readonly signal: AbortSignal;
}

/** Open one exchange lazily, on the first output read of an attempt. */
export type Connect = (
  signal: AbortSignal,
) => FrameCarrier | Promise<FrameCarrier>;

/**
 * A unary carrier for preflightOperation: one OperationInvocationInput text in,
 * one OperationPreflightResult text or InvocationError text out. How a unary
 * failure is carried is the remote binding's kind's choice.
 */
export type PreflightCarrier = (
  input: string,
  signal: AbortSignal,
) => Promise<
  | {
      /** The remote answered with an OperationPreflightResult. */
      readonly kind: "result";
      /** Exact OperationPreflightResult JSON text. The delegate bounds and checks it before use. */
      readonly text: string;
    }
  | {
      /** The remote could not answer and sent an InvocationError. */
      readonly kind: "error";
      /** Exact InvocationError JSON text. The delegate bounds and checks it, and a challenge here becomes ERR_EXECUTION_FAILED. */
      readonly text: string;
    }
  | {
      /** The carrier lost the exchange without an answer. The delegate reports ERR_TRANSPORT_CLOSED and does not retry. */
      readonly kind: "lost";
    }
>;

/**
 * Bound one carrier wait by `signal`: settle as `start()` does, or resolve with
 * `fallback` once `signal` aborts, whichever comes first. Used instead of racing a
 * shared lifetime promise, whose reactions (and the values they settle) would
 * accumulate with every wait until the lifetime ends. Each wait unsubscribes when it settles. A private
 * backup also wakes waits if a carrier stops the public abort event.
 *
 * `start` is not called if `signal` has already aborted. A synchronous throw is
 * a rejection. A settlement after the abort is ignored; a rejection then is
 * handled, so it is never reported as unhandled.
 */
export function unlessAborted<T, F>(
  signal: AbortSignal,
  fallback: F,
  start: () => Promise<T>,
  backup?: AbortSignal,
): Promise<T | F> {
  if (signal.aborted || backup?.aborted) return Promise.resolve(fallback);
  return new Promise<T | F>((resolve, reject) => {
    const settle =
      <V>(finish: (value: V) => void) =>
      (value: V): void => {
        signal.removeEventListener("abort", onAbort);
        backup?.removeEventListener("abort", onAbort);
        finish(value);
      };
    const onAbort = (): void => settle(resolve)(fallback);
    signal.addEventListener("abort", onAbort, { once: true });
    backup?.addEventListener("abort", onAbort, { once: true });
    let work: Promise<T>;
    try {
      work = Promise.resolve(start());
    } catch (cause) {
      work = Promise.reject(cause);
    }
    work.then(settle(resolve), settle(reject));
  });
}
