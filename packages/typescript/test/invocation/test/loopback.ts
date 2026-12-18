/**
 * Test fixture: an in-memory frame exchange, kept from the trial's carrier.ts.
 * The SDK ships only the carrier types; this factory exists for tests.
 */
import type {
  Connect,
  FrameServerEnd,
} from "../../../dist/invocation/carrier.js";

class Wake {
  #waiters: (() => void)[] = [];
  wait(signal?: AbortSignal): Promise<void> {
    return new Promise((resolve, reject) => {
      if (signal?.aborted) {
        reject(signal.reason);
        return;
      }
      const onAbort = (): void => reject(signal?.reason);
      signal?.addEventListener("abort", onAbort, { once: true });
      this.#waiters.push(() => {
        signal?.removeEventListener("abort", onAbort);
        resolve();
      });
    });
  }
  notify(): void {
    const waiters = this.#waiters;
    this.#waiters = [];
    for (const waiter of waiters) waiter();
  }
}

/** One bounded direction of a loopback exchange. */
class Pipe {
  readonly #capacity: number;
  readonly #wake = new Wake();
  #items: string[] = [];
  #ended = false;
  #broken = false;

  constructor(capacity: number) {
    this.#capacity = capacity;
  }

  async write(
    frame: string,
    signal?: AbortSignal,
  ): Promise<"accepted" | "closed"> {
    for (;;) {
      if (this.#ended || this.#broken) return "closed";
      if (this.#items.length < this.#capacity) {
        this.#items.push(frame);
        this.#wake.notify();
        return "accepted";
      }
      await this.#wake.wait(signal);
    }
  }

  async read(signal?: AbortSignal): Promise<string | undefined> {
    for (;;) {
      if (this.#broken) return undefined;
      const frame = this.#items.shift();
      if (frame !== undefined) {
        this.#wake.notify();
        return frame;
      }
      if (this.#ended) return undefined;
      await this.#wake.wait(signal);
    }
  }

  end(): void {
    this.#ended = true;
    this.#wake.notify();
  }

  /** Lose the connection: queued frames are discarded. */
  break(): void {
    this.#broken = true;
    this.#items = [];
    this.#wake.notify();
  }
}

export interface LoopbackOptions {
  /** Frames buffered per direction. */
  readonly capacity?: number;
  /** Lose the exchange after the client has read this many frames. */
  readonly loseAfterFrames?: number;
}

export interface LoopbackStats {
  connections: number;
  framesToServer: number;
  framesToClient: number;
  aborts: number;
}

/**
 * An in-memory exchange factory. `serve` runs once per connection with the
 * server end; the stats let tests prove that no attempt was replayed.
 */
export function loopback(
  serve: (end: FrameServerEnd) => Promise<void>,
  options: LoopbackOptions = {},
): { readonly connect: Connect; readonly stats: LoopbackStats } {
  const stats: LoopbackStats = {
    connections: 0,
    framesToServer: 0,
    framesToClient: 0,
    aborts: 0,
  };
  const connect: Connect = () => {
    stats.connections++;
    const up = new Pipe(options.capacity ?? 2);
    const down = new Pipe(options.capacity ?? 2);
    const lifetime = new AbortController();
    let read = 0;
    const lose = (): void => {
      up.break();
      down.break();
      lifetime.abort();
    };
    const server: FrameServerEnd = {
      read: () => up.read(),
      write: async (frame) => {
        const result = await down.write(frame);
        if (result === "accepted") stats.framesToClient++;
        return result;
      },
      end: () => down.end(),
      signal: lifetime.signal,
    };
    // The server runs independently; its failures are its own.
    serve(server).catch(() => lose());
    return {
      write: async (frame, signal) => {
        const result = await up.write(frame, signal);
        if (result === "accepted") stats.framesToServer++;
        return result;
      },
      end: () => up.end(),
      read: async (signal) => {
        if (
          options.loseAfterFrames !== undefined &&
          read >= options.loseAfterFrames
        ) {
          lose();
          return undefined;
        }
        const frame = await down.read(signal);
        if (frame !== undefined) read++;
        return frame;
      },
      abort: () => {
        stats.aborts++;
        lose();
      },
    };
  };
  return { connect, stats };
}
