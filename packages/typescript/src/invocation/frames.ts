/**
 * The pinned operation-invoker 0.1 frames (OperationInvokerInputFrame and
 * OperationInvokerOutputFrame), encoded by exact text splicing so values,
 * interface bytes, context and error data are relayed unchanged.
 */
import {
  checkClosed,
  frameMembers,
  checkJson,
  scanClosedMembers,
  isScanFailure,
  kindOf,
  objectMembers,
} from "./exact-json.js";
import { scannedJson, type Json } from "./json.js";
import {
  errorFromMembers,
  Context,
  failure,
  hasLoneSurrogate,
  validBindingKey,
  InvocationError,
  isBoundaryFailure,
  type BoundaryFailure,
} from "./errors.js";
import type { OutputEvent } from "./channel.js";
import { admittedSelection, type OperationAddress } from "./operation.js";
import {
  addressByPresence,
  adviceRequired,
  operationEnvelope,
  type FrameShape,
  frameFailure,
  inputFrames,
  outputFrames,
} from "./routing.js";

const str = (value: string): string => JSON.stringify(value);

/**
 * Bytes a frame may spend beyond its value or error and its binding: member
 * names, punctuation and insignificant whitespace. Frames are bounded by this
 * before they are parsed.
 */
export const FRAME_SLACK = 1024;

/** Most bytes a binding member can take: a JSON string may escape each UTF-16 unit as six bytes. */
export function bindingBytes(keys: Iterable<string>): number {
  let longest = 0;
  for (const key of keys) longest = Math.max(longest, key.length);
  return 6 * longest + 2;
}

/** The OperationInvocationInput payload, with the interface's exact text. */
export interface OpenInput {
  readonly interfaceText: string;
  readonly address: OperationAddress;
  readonly context: Context | undefined;
}

export function encodeOpenInput(input: OpenInput): string {
  const parts = [`"interface":${input.interfaceText}`];
  if (input.address.kind === "binding") {
    parts.push(`"binding":${str(input.address.binding)}`);
  } else {
    parts.push(`"operation":${str(input.address.name)}`);
    if (input.address.selection !== undefined)
      parts.push(`"selection":[${input.address.selection.map(str).join(",")}]`);
  }
  if (input.context !== undefined)
    parts.push(`"context":${input.context.value.text}`);
  return `{${parts.join(",")}}`;
}

export const encodeOpen = (input: OpenInput): string =>
  `{"kind":"open","input":${encodeOpenInput(input)}}`;
export const encodeInput = (value: Json): string =>
  `{"kind":"input","value":${value.text}}`;
export const CLOSE_FRAME = `{"kind":"close"}`;

export function encodeOutputFrame(
  event: OutputEvent,
  binding: string | undefined,
): string {
  const b = binding === undefined ? "" : `,"binding":${str(binding)}`;
  switch (event.kind) {
    case "output":
      return `{"kind":"output"${b},"value":${event.value.text}}`;
    case "input-closed":
      return `{"kind":"input_closed"${b}}`;
    case "complete":
      return `{"kind":"complete"${b}}`;
    case "error":
      return `{"kind":"error"${b},"error":${event.error.toText()}}`;
  }
}

function frameShape(
  members: Map<string, string>,
  shapes: ReadonlyMap<string, FrameShape>,
): { kind: string; payload?: string } | undefined {
  const kind = frameString(members.get("kind"));
  if (kind === undefined) return undefined;
  const shape = shapes.get(kind);
  if (shape === undefined) return undefined;
  for (const name of members.keys())
    if (!shape.allowed.includes(name)) return undefined;
  return { kind, payload: shape.payload };
}

function frameString(raw: string | undefined): string | undefined {
  if (raw === undefined || kindOf(raw) !== "string") return undefined;
  return JSON.parse(raw) as string;
}

function selectedBinding(raw: string | undefined): string | undefined {
  const value = frameString(raw);
  return validBindingKey(value) ? value : undefined;
}

/** A local limit leaves the rest of the frame unexamined. */
export function frameError(finding: BoundaryFailure): InvocationError {
  return InvocationError.of(
    frameFailure[Number(finding.kind === "frame-resource-limit")],
  );
}

/**
 * Decode one output frame. The
 * frame and its error object are envelopes: a value or error data keeps the
 * whole MAX_DEPTH of its own.
 */
export function decodeOutputFrame(
  text: string,
):
  | { readonly binding: string | undefined; readonly event: OutputEvent }
  | BoundaryFailure {
  if (typeof text !== "string") return failure("frame-protocol");
  const fields = frameMembers(text, "error");
  if (isScanFailure(fields))
    return failure(
      fields.reason === "depth-limit"
        ? "frame-resource-limit"
        : "frame-protocol",
    );
  const members = fields.outer;
  const shape = frameShape(members, outputFrames);
  if (!shape) return failure("frame-protocol", "/kind");
  let binding: string | undefined;
  if (members.has("binding")) {
    binding = selectedBinding(members.get("binding"));
    if (binding === undefined) return failure("frame-protocol", "/binding");
  }
  // The binding check precedes payload admission, even for a frame
  // missing both. The Rust descriptor names the required payload.
  const { kind, payload } = shape;
  const value = payload === undefined ? undefined : members.get(payload);
  if (payload !== undefined && value === undefined)
    return failure("frame-protocol", "/" + payload);
  switch (kind) {
    case "output":
      return { binding, event: { kind: "output", value: scannedJson(value!) } };
    case "input_closed":
      return { binding, event: { kind: "input-closed" } };
    case "complete":
      return { binding, event: { kind: "complete" } };
    case "error": {
      const error = errorFromMembers(fields.child);
      if (!(error instanceof InvocationError))
        return failure("frame-protocol", "/error");
      return { binding, event: { kind: "error", error } };
    }
    default:
      return failure("frame-protocol", "/kind");
  }
}

export type InputFrame =
  | { readonly kind: "open"; readonly input: OpenInput }
  | { readonly kind: "input"; readonly value: Json }
  | { readonly kind: "close" };

/** Decode an OperationInvocationInput object, honoring its oneOf addressing forms. */
export function decodeOpenInput(text: string): OpenInput | BoundaryFailure {
  const members = scanClosedMembers(text, operationEnvelope);
  if (isScanFailure(members) && members.reason === "depth-limit")
    return failure("frame-resource-limit");
  if (!members || isScanFailure(members))
    return failure("frame-protocol", "/input");
  return openFromMembers(members);
}

function openFromMembers(
  members: Map<string, string>,
): OpenInput | BoundaryFailure {
  const interfaceText = members.get("interface");
  if (interfaceText === undefined || kindOf(interfaceText) !== "object")
    return failure("frame-protocol", "/input/interface");
  const operation = members.get("operation");
  const binding = members.get("binding");
  const selection = members.get("selection");
  // Address names are Unicode scalar strings: an escaped lone surrogate is exact JSON but no valid name.
  let address: OperationAddress;
  // Observe presence, including an explicit null. Rust decides which
  // combinations are meaningful before we read the actual name.
  const presence =
    (operation === undefined ? 0 : 4) +
    (binding === undefined ? 0 : 2) +
    (selection === undefined ? 0 : 1);
  const form = addressByPresence[presence];
  if (!form)
    return failure(
      "frame-protocol",
      binding === undefined ? "/input" : "/input/binding",
    );
  if (form === "binding") {
    if (binding === undefined || kindOf(binding) !== "string")
      return failure("frame-protocol", "/input/binding");
    const key = JSON.parse(binding) as string;
    if (hasLoneSurrogate(key))
      return failure("unpaired-string", "/input/binding");
    address = { kind: "binding", binding: key };
  } else if (operation !== undefined && kindOf(operation) === "string") {
    const name = JSON.parse(operation) as string;
    if (hasLoneSurrogate(name))
      return failure("unpaired-string", "/input/operation");
    let keys: string[] | undefined;
    if (selection !== undefined) {
      // Flat first, so the ordinary parse below never meets deep data.
      const flat =
        kindOf(selection) === "array" &&
        checkJson(selection, "none", 1) === undefined;
      const parsed: unknown = flat ? JSON.parse(selection) : undefined;
      if (
        !Array.isArray(parsed) ||
        !parsed.every((key) => typeof key === "string") ||
        !admittedSelection(parsed)
      ) {
        return failure("frame-protocol", "/input/selection");
      }
      keys = parsed as string[];
      const at = keys.findIndex((key) => hasLoneSurrogate(key));
      if (at >= 0) return failure("unpaired-string", `/input/selection/${at}`);
    }
    address =
      keys === undefined
        ? { kind: "operation", name }
        : { kind: "operation", name, selection: keys };
  } else {
    return failure("frame-protocol", "/input");
  }
  const contextText = members.get("context");
  let context: Context | undefined;
  if (contextText !== undefined) {
    const parsed = Context.parse(scannedJson(contextText));
    if (isBoundaryFailure(parsed)) return parsed;
    context = parsed;
  }
  return { interfaceText, address, context };
}

/** The frame and its open input are envelopes: interface, context and input values keep the whole MAX_DEPTH. */
export function decodeInputFrame(text: string): InputFrame | BoundaryFailure {
  if (typeof text !== "string") return failure("frame-protocol");
  const fields = frameMembers(text, "input");
  if (isScanFailure(fields))
    return failure(
      fields.reason === "depth-limit"
        ? "frame-resource-limit"
        : "frame-protocol",
    );
  const members = fields.outer;
  const shape = frameShape(members, inputFrames);
  if (!shape) return failure("frame-protocol", "/kind");
  const { kind, payload } = shape;
  const value = payload === undefined ? undefined : members.get(payload);
  if (payload !== undefined && value === undefined)
    return failure("frame-protocol", "/" + payload);
  if (kind === "open") {
    const input = checkClosed(fields.child, operationEnvelope);
    if (input === undefined) return failure("frame-protocol", "/input");
    const decoded = openFromMembers(input);
    return isBoundaryFailure(decoded)
      ? decoded
      : { kind: "open", input: decoded };
  }
  if (kind === "input") return { kind: "input", value: scannedJson(value!) };
  if (kind === "close") return { kind: "close" };
  return failure("frame-protocol", "/kind");
}

/**
 * Decode an OperationPreflightResult `{binding, challenge}`; challenge null is no
 * prediction. The pinned schema does not close this object, so other members are ignored.
 */
export function decodePreflightResult(
  text: string,
):
  | { readonly binding: string; readonly challenge: Json | null }
  | BoundaryFailure {
  if (typeof text !== "string") return failure("invalid-carrier");
  const members = objectMembers(text);
  if (isScanFailure(members)) return failure("invalid-carrier");
  for (const name of adviceRequired)
    if (!members.has(name)) return failure("invalid-carrier");
  const binding = selectedBinding(members.get("binding"));
  if (binding === undefined) return failure("invalid-carrier");
  const challenge = members.get("challenge")!;
  return {
    binding,
    challenge: kindOf(challenge) === "null" ? null : scannedJson(challenge),
  };
}

export function encodePreflightResult(
  binding: string,
  challenge: Json | null,
): string {
  return `{"binding":${str(binding)},"challenge":${challenge === null ? "null" : challenge.text}}`;
}
