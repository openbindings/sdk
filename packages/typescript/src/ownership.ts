/** Private disposable-handle ownership, with no domain-policy authority. */
import {
  SdkError,
  freeRaw,
  generation,
  requireUsable,
  wasmFinalizer,
} from "./diagnostics.js";
/** @internal */
export { freeRaw } from "./diagnostics.js";

export type Raw = { free(): void };

/** @internal */
export const finalizer =
  typeof FinalizationRegistry === "undefined"
    ? undefined
    : wasmFinalizer<Raw>((raw) => raw.free());

/** @internal */
export const handles = new WeakMap<object, { raw: Raw; generation: symbol }>();

/** @internal */
export function registerHandle(owner: object, raw: Raw): void {
  handles.set(owner, { raw, generation });
  finalizer?.register(owner, raw, owner);
}

/** @internal */
export function handle<T extends Raw>(owner: Managed): T {
  requireUsable();
  const record = handles.get(owner);
  if (!record)
    throw new SdkError("disposed-handle", "This SDK handle has been disposed.");
  if (record.generation !== generation)
    throw new SdkError(
      "disposed-handle",
      "This SDK handle belongs to a replaced WebAssembly instance. Acquire a new handle.",
    );
  return record.raw as T;
}

export abstract class Managed {
  protected constructor(raw: Raw) {
    registerHandle(this, raw);
  }
  /** Whether this handle has been released or its Wasm instance replaced. */
  get disposed(): boolean {
    return handles.get(this)?.generation !== generation;
  }
  /** Release this owner deterministically and idempotently. While the instance is trapped, owner access throws wasm-trap. After replacement, access to its owners throws disposed-handle. Disposal skips Wasm in both cases. Release does not guarantee reduced process RSS or Wasm memory capacity. */
  dispose(): void {
    const record = handles.get(this);
    if (record) {
      handles.delete(this);
      finalizer?.unregister(this);
      if (record.generation === generation) freeRaw(record.raw);
    }
  }
  /** Explicit resource-management alias for dispose(); use with JavaScript using where supported. */
  [Symbol.dispose](): void {
    this.dispose();
  }
}

/** @internal */
export function adopt<R extends Raw, T>(raw: R, construct: (raw: R) => T): T {
  try {
    return construct(raw);
  } catch (error) {
    freeRaw(raw);
    throw error;
  }
}
