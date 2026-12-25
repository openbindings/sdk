/**
 * The routing view invokers read from an interface document. Invocation
 * performs no conformance check of its own: obtain a view with `interfaceView`
 * from a `ConformantDocument` the host has already validated.
 */
import type { Json } from "./json.js";

/**
 * One binding as routing sees it. Plain data: it holds no handle or document
 * reference and needs no disposal.
 */
export interface BindingRecord {
  /** The binding's key in the document's `bindings` map. */
  readonly key: string;
  /** Key of the operation this binding realizes. */
  readonly operation: string;
  /** Key of the source this binding uses. */
  readonly source: string;
  /** The source's kind, the only input to `CanActOnKind.canActOn`. */
  readonly kind: string;
  /** The binding's data as invocation Json, or undefined when it declares none. Read by providers only. */
  readonly data: Json | undefined;
  /**
   * The source's data as invocation Json, or undefined when it declares none.
   * `interfaceView` gives it. A view made by hand must give it too where the
   * source has data, since a provider reads undefined as none. Read by
   * providers only.
   */
  readonly sourceData?: Json | undefined;
}

/**
 * A read-only routing view of one interface document, owned by whoever made
 * it. Invokers never dispose, mutate or cache it beyond a call: they read it
 * during admission and selection and, for an admitted attempt, again when
 * provider work starts and as delegated frames arrive. Keep whatever backs it
 * usable, with stable answers, until every attempt and preflight using it has
 * settled.
 */
export interface InterfaceView {
  /** Exact document text. A delegate sends it unchanged, so it must be one JSON object. */
  readonly text: string;
  /** Operation key whose key or alias equals `name` (one flat namespace), or undefined. */
  operationIdentifiedBy(name: string): string | undefined;
  /** The binding with this key, or undefined when the document has none. */
  binding(key: string): BindingRecord | undefined;
  /**
   * Bindings of an operation in ascending UTF-8 byte order of their keys (the
   * Rust SDK's order), or an empty array. The order is no routing preference:
   * it only makes candidate lists deterministic.
   */
  operationBindings(operation: string): readonly BindingRecord[];
}
