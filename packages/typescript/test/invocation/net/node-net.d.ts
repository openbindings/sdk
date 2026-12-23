/**
 * The few `node:net`, `node:http` and `node:child_process` declarations the loopback network test uses, so
 * it needs no @types/node. Only tsconfig.net.json includes this file; src/ never imports Node.
 * `allowHalfOpen` is required here (optional in Node) so neither side can rely on Node's default.
 */
declare module "node:net" {
  interface AddressInfo {
    readonly address: string;
    readonly family: string;
    readonly port: number;
  }

  interface Socket {
    readonly destroyed: boolean;
    /** From stream.Duplex: whether a received FIN leaves this side's output open. */
    readonly allowHalfOpen: boolean;
    /** From stream.Writable: true once `end()` has been called (by this code, or by Node after the peer's FIN when not half-open). */
    readonly writableEnded: boolean;
    setEncoding(encoding: "utf8"): this;
    setNoDelay(noDelay?: boolean): this;
    write(data: string, callback?: (error?: Error | null) => void): boolean;
    end(): this;
    destroy(): this;
    /** Sends RST instead of FIN (Node >= 18.3), so the peer sees loss rather than an orderly end. */
    resetAndDestroy(): this;
    pause(): this;
    resume(): this;
    /** From stream.Readable: true once `pause()` stopped the flow of "data" events. */
    isPaused(): boolean;
    /** From stream.Readable: units buffered in the stream, unread (characters, since the encoding is set). */
    readonly readableLength: number;
    /** From stream.Readable: past this, Node stops reading the socket until the stream is read. */
    readonly readableHighWaterMark: number;
    on(event: "data", listener: (chunk: string) => void): this;
    on(event: "end" | "close", listener: () => void): this;
    /** `code` is Node's system error code, e.g. "ECONNRESET" when the peer's RST was read. */
    on(
      event: "error",
      listener: (error: Error & { readonly code?: string }) => void,
    ): this;
    once(event: "connect", listener: () => void): this;
    once(event: "error", listener: (error: Error) => void): this;
  }

  interface Server {
    listen(port: number, host: string, callback: () => void): this;
    address(): AddressInfo | string | null;
    close(callback?: (error?: Error) => void): this;
  }

  function createServer(
    options: { readonly allowHalfOpen: boolean },
    listener: (socket: Socket) => void,
  ): Server;
  function connect(options: {
    readonly host: string;
    readonly port: number;
    readonly allowHalfOpen: boolean;
  }): Socket;
}

declare module "node:http" {
  import type { Server } from "node:net";

  interface IncomingMessage {
    /** True once the whole request was received and parsed: the sender finished it. */
    readonly complete: boolean;
    setEncoding(encoding: "utf8"): this;
    on(event: "data", listener: (chunk: string) => void): this;
    on(event: "end", listener: () => void): this;
    on(event: "error", listener: (error: Error) => void): this;
  }

  interface ServerResponse {
    write(data: string): boolean;
    end(): this;
    on(event: "error", listener: (error: Error) => void): this;
  }

  function createServer(
    listener: (request: IncomingMessage, response: ServerResponse) => void,
  ): Server;
}

declare module "node:child_process" {
  interface ChildProcess {
    kill(signal: "SIGKILL"): boolean;
    once(
      event: "exit",
      listener: (code: number | null, signal: string | null) => void,
    ): this;
  }

  function spawn(
    command: string,
    args: readonly string[],
    options: { readonly stdio: "ignore" },
  ): ChildProcess;
}
