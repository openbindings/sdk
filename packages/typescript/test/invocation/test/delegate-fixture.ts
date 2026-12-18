/**
 * An independently authored invokeOperation server for example.modes@1. It is
 * written directly against the pinned operation-invoker 0.1 frame descriptions
 * and shares no lifecycle, selection or frame code with the SDK — only its exact
 * scanner (to keep value spellings) and the carrier types.
 */
import { objectMembers, isScanFailure } from "./sdk.ts";
import type { FrameServerEnd, PreflightCarrier } from "./sdk.ts";
import { CHALLENGE_TEXT, KIND } from "./data.ts";

type Doc = {
  operations?: Record<string, { aliases?: string[] }>;
  sources?: Record<string, { kind?: string }>;
  bindings?: Record<
    string,
    { operation?: string; source?: string; data?: unknown }
  >;
};

const err = (code: string, data?: string): string =>
  data === undefined
    ? `{"code":"${code}"}`
    : `{"code":"${code}","data":${data}}`;

interface Opened {
  doc: Doc;
  operation?: string;
  binding?: string;
  selection?: string[];
  context?: string;
}

function readOpen(inputText: string): Opened | undefined {
  const input = objectMembers(inputText);
  if (isScanFailure(input)) return undefined;
  const iface = input.get("interface");
  if (iface === undefined) return undefined;
  const opened: Opened = { doc: JSON.parse(iface) as Doc };
  const operation = input.get("operation");
  const binding = input.get("binding");
  const selection = input.get("selection");
  const context = input.get("context");
  if (operation !== undefined)
    opened.operation = JSON.parse(operation) as string;
  if (binding !== undefined) opened.binding = JSON.parse(binding) as string;
  if (selection !== undefined)
    opened.selection = JSON.parse(selection) as string[];
  if (context !== undefined) opened.context = context;
  return opened;
}

/** Returns the binding key, or an error object text. */
function choose(opened: Opened): { key: string } | { error: string } {
  const bindings = opened.doc.bindings ?? {};
  const sources = opened.doc.sources ?? {};
  const has = (key: string): boolean => Object.hasOwn(bindings, key);
  if (opened.binding !== undefined)
    return has(opened.binding)
      ? { key: opened.binding }
      : { error: err("ERR_BINDING_NOT_FOUND") };
  const name = opened.operation ?? "";
  let op: string | undefined;
  for (const [key, decl] of Object.entries(opened.doc.operations ?? {})) {
    if (key === name || (decl.aliases ?? []).includes(name)) op = key;
  }
  if (op === undefined) return { error: err("ERR_OPERATION_NOT_FOUND") };
  const usable = (key: string): boolean =>
    sources[bindings[key]?.source ?? ""]?.kind === KIND;
  if (opened.selection !== undefined) {
    if (
      opened.selection.some(
        (key) => !has(key) || bindings[key]?.operation !== op,
      )
    )
      return { error: err("ERR_BINDING_NOT_FOUND") };
    const key = opened.selection.find(usable);
    return key === undefined
      ? { error: err("ERR_BINDING_NOT_FOUND") }
      : { key };
  }
  const candidates = Object.keys(bindings)
    .filter((key) => bindings[key]?.operation === op && usable(key))
    .sort();
  if (candidates.length > 1)
    return {
      error: err(
        "ERR_BINDING_SELECTION_REQUIRED",
        JSON.stringify({ candidates }),
      ),
    };
  const sole = candidates[0];
  return sole === undefined
    ? { error: err("ERR_BINDING_NOT_FOUND") }
    : { key: sole };
}

export async function delegateFixture(end: FrameServerEnd): Promise<void> {
  const firstText = await end.read();
  if (firstText === undefined) return;
  const first = objectMembers(firstText);
  const openInput = isScanFailure(first) ? undefined : first.get("input");
  const opened = openInput === undefined ? undefined : readOpen(openInput);
  if (opened === undefined) {
    await end.write(`{"kind":"error","error":${err("ERR_FRAME_PROTOCOL")}}`);
    return end.end();
  }
  const chosen = choose(opened);
  if ("error" in chosen) {
    await end.write(`{"kind":"error","error":${chosen.error}}`);
    return end.end();
  }
  const key = chosen.key;
  let named = false;
  const tag = (): string => {
    if (named) return "";
    named = true;
    return `,"binding":${JSON.stringify(key)}`;
  };
  const emit = (value: string): Promise<"accepted" | "closed"> =>
    end.write(`{"kind":"output"${tag()},"value":${value}}`);
  const finish = async (error?: string): Promise<void> => {
    await end.write(
      error === undefined
        ? `{"kind":"complete"${tag()}}`
        : `{"kind":"error"${tag()},"error":${error}}`,
    );
    end.end();
  };
  let inputDone = false;
  const nextInput = async (): Promise<string | undefined> => {
    while (!inputDone) {
      const text = await end.read();
      if (text === undefined) break;
      const frame = objectMembers(text);
      if (isScanFailure(frame)) break;
      const kind = frame.get("kind");
      if (kind === '"input"') return frame.get("value");
      if (kind === '"close"') break;
    }
    inputDone = true;
    return undefined;
  };
  const closeInput = (): Promise<"accepted" | "closed"> => {
    inputDone = true;
    return end.write(`{"kind":"input_closed"${tag()}}`);
  };
  const granted =
    opened.context !== undefined &&
    (JSON.parse(opened.context) as Record<string, unknown>)["accessToken"] ===
      "granted";
  const echo = async (): Promise<void> => {
    for (let v = await nextInput(); v !== undefined; v = await nextInput())
      await emit(v);
    await finish();
  };

  const mode = opened.doc.bindings?.[key]?.data;
  switch (mode) {
    case "null":
      await emit("null");
      return finish();
    case "echo":
      return echo();
    case "count": {
      let n = 0;
      while ((await nextInput()) !== undefined) n++;
      await emit(String(n));
      return finish();
    }
    case "server":
      await closeInput();
      for (let i = 0; i < 23; i++) await emit(String(i));
      return finish();
    case "duplex": {
      const reading = (async () => {
        let n = 0;
        while ((await nextInput()) !== undefined) n++;
        return n;
      })();
      for (let i = 0; i < 37; i++) await emit(String(i));
      return finish(
        (await reading) === 37 ? undefined : err("ERR_EXECUTION_FAILED"),
      );
    }
    case "early-close":
      await closeInput();
      await emit("7");
      return finish();
    case "output-error":
      await emit("1");
      return finish(err("custom.failed", "null"));
    case "refused":
      return finish(err("ERR_REFUSED"));
    case "refused-null":
      return finish(err("ERR_REFUSED", "null"));
    case "refused-reason":
      return finish(err("ERR_REFUSED", '{"reason":"quota"}'));
    case "challenge":
      return granted ? echo() : finish(err("CONTEXT_REQUIRED", CHALLENGE_TEXT));
    case "output-challenge":
      await emit("1");
      return finish(err("CONTEXT_REQUIRED", CHALLENGE_TEXT));
    case "first-only":
      await nextInput();
      return finish();
    case "park":
      await new Promise<void>((resolve) => {
        if (end.signal.aborted) resolve();
        else
          end.signal.addEventListener("abort", () => resolve(), { once: true });
      });
      return finish(err("ERR_CANCELLED"));
    case "throw":
      return finish(err("ERR_EXECUTION_FAILED"));
    case "flood":
      for (let i = 0; i < 1000; i++) await emit(String(i));
      return finish();
    default:
      return finish();
  }
}

/** Independent preflightOperation answers for the same modes. */
export const fixturePreflight: PreflightCarrier = async (input) => {
  const opened = readOpen(input);
  if (opened === undefined)
    return { kind: "error", text: err("ERR_FRAME_PROTOCOL") };
  const chosen = choose(opened);
  if ("error" in chosen) return { kind: "error", text: chosen.error };
  const mode = opened.doc.bindings?.[chosen.key]?.data;
  const granted =
    opened.context !== undefined &&
    (JSON.parse(opened.context) as Record<string, unknown>)["accessToken"] ===
      "granted";
  // The raw server answer; the delegate refuses a challenge carried as an error.
  if (mode === "preflight-context-error")
    return { kind: "error", text: err("CONTEXT_REQUIRED", CHALLENGE_TEXT) };
  const challenge = mode === "challenge" && !granted ? CHALLENGE_TEXT : "null";
  return {
    kind: "result",
    text: `{"binding":${JSON.stringify(chosen.key)},"challenge":${challenge}}`,
  };
};
