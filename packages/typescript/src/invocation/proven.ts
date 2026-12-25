/**
 * The SDK document adapter: a detached, frozen `InterfaceView` over a
 * `ConformantDocument`, the routing view invokers read. Every answer is the
 * proof's own effective entry, read eagerly and once: aliases, operations,
 * sources and bindings reached through native references are the ones the
 * proof established, never a reparse of `text`. The view holds no proof,
 * owner or handle, so it survives disposal of the proof and of every owner it
 * came from, and needs no disposal itself. The proof stays the caller's to dispose.
 *
 * Only the core's types are imported: this entry loads no Wasm and has no
 * second document reader.
 */
import type { ConformantDocument } from "../document.js";
import type { ExactJson } from "../json.js";
import type { NativeEntry } from "../assessment.js";
import type { BindingRecord, InterfaceView } from "./document.js";
import { checkJson } from "./exact-json.js";
import { scannedJson, type Json } from "./json.js";

/** A `BindingRecord` that always says what data its source has. */
export interface ProvenBindingRecord extends BindingRecord {
  /** Exact data of the binding's source, absent when the source has none. JSON null is a value. */
  readonly sourceData: Json | undefined;
}

/**
 * What the proof needed besides `text`. A delegate sends `text` alone: the
 * frames carry no resources, and inlining them would change the interface the
 * remote proves, so nothing here is flattened. When `selfContained` is false,
 * the remote host must hold the same representation at every listed URI, and
 * assess with them, to reach the same entries; otherwise it cannot establish
 * this proof and should refuse. Deciding to delegate is the caller's policy.
 */
export interface NativeReferences {
  /**
   * The proof retains native reference chains (as its own `retainsNativeChains` says), so `chain` can trace its
   * entries. An explicit assessment always does; ordinary validation
   * may too, for example when it followed local references. It says nothing of
   * supplied resources: `resources` and `selfContained` report those.
   */
  readonly retainsNativeChains: boolean;
  /** Some entry was reached through a native reference, local or external (`usesNativeReferences`). */
  readonly used: boolean;
  /** Each supplied URI a native reference chain reached, once. The order carries no meaning. */
  readonly resources: readonly string[];
  /**
   * True only when every effective entry was found within `text`: no hop left the
   * consumer, and every chain could be traced. False with no resources means the
   * adapter could not establish that. Says nothing of JSON Schema references.
   */
  readonly selfContained: boolean;
}

/**
 * The detached, frozen InterfaceView that `interfaceView` returns. Its records
 * also carry source data, and `references` reports what the proof needed
 * besides `text`. It holds no proof and grants no authority to delegate.
 */
export interface ProvenInterfaceView extends InterfaceView {
  binding(key: string): ProvenBindingRecord | undefined;
  /** Bindings of an operation key in the core's lexical order (UTF-8 bytes, as Rust selection sees them). Order carries no preference. */
  operationBindings(operation: string): readonly ProvenBindingRecord[];
  /** What the proof needed besides `text`. Check it before delegating, because a remote host must hold the same resources to prove the same interface. */
  readonly references: NativeReferences;
}

// The original bytes, byte for byte: a leading BOM stays, and invalid UTF-8 throws.
const UTF8 = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });

const NONE: readonly ProvenBindingRecord[] = Object.freeze([]);

const PROOF_METHODS = [
  "toBytes",
  "operations",
  "operationBindings",
  "bindings",
  "bindingData",
  "sources",
  "sourceData",
  "dependencies",
  "examples",
  "chain",
] as const;

/**
 * A shape check only. A runtime import of the core's brand check would load the
 * Wasm runtime into this entry, so the SDK's own handle check on each call is
 * what refuses a released proof or a non-conformant owner of the same shape.
 */
function requireProof(value: unknown): asserts value is ConformantDocument {
  if (
    typeof value !== "object" ||
    value === null ||
    PROOF_METHODS.some(
      (name) => typeof (value as Record<string, unknown>)[name] !== "function",
    )
  ) {
    throw Object.assign(new TypeError("A ConformantDocument is required."), {
      code: "document-conformance",
    });
  }
}

function invariant(message: string): never {
  throw Object.assign(
    new Error(`The proof broke an adapter assumption: ${message}.`),
    { code: "proof-invariant" },
  );
}

/** Wrap an acquired exact value and release its owner, also when reading it fails. */
function exact(read: () => ExactJson | undefined): Json | undefined {
  const owner = read();
  if (owner === undefined) return undefined;
  try {
    // The core's exact token text, without surrounding whitespace: wrapped, never reparsed or re-serialized.
    const text = owner.text;
    // Default core limits keep data well inside MAX_DEPTH; a proof admitted with a larger maxDepth may not.
    if (checkJson(text, "none") !== undefined) {
      throw Object.assign(
        new RangeError("Exact data nests deeper than an invocation value may."),
        { code: "depth-limit" },
      );
    }
    return scannedJson(text);
  } finally {
    owner.dispose();
  }
}

/** Every key and alias of the proved shared namespace, to its operation key. */
function namespace(proof: ConformantDocument): Map<string, string> {
  const names = new Map<string, string>();
  for (const { key, aliases } of proof.operations()) {
    for (const name of [key, ...(aliases ?? [])]) {
      const owner = names.get(name);
      if (owner !== undefined && owner !== key)
        invariant("a name identifies two operations");
      names.set(name, key);
    }
  }
  return names;
}

function entries(
  proof: ConformantDocument,
  operations: readonly string[],
): NativeEntry[] {
  const all: NativeEntry[] = [];
  for (const key of operations) {
    all.push({ kind: "operation", key });
    for (const example of proof.examples(key) ?? [])
      all.push({ kind: "example", operation: key, key: example.key });
  }
  for (const { key } of proof.sources() ?? [])
    all.push({ kind: "source", key });
  for (const { key } of proof.bindings() ?? [])
    all.push({ kind: "binding", key });
  for (const { key } of proof.dependencies() ?? [])
    all.push({ kind: "dependency", key });
  return all;
}

function nativeReferences(
  proof: ConformantDocument,
  operations: readonly string[],
): NativeReferences {
  const retainsNativeChains = proof.retainsNativeChains;
  const used = proof.usesNativeReferences;
  if (typeof retainsNativeChains !== "boolean" || typeof used !== "boolean")
    invariant("reference flags are not booleans");
  const resources = new Set<string>();
  let traced = true;
  if (used) {
    for (const entry of entries(proof, operations)) {
      // A chain borrows the proof; its sites are detached copies and nothing is acquired.
      const chain = proof.chain(entry);
      if (chain === undefined) {
        // A compact by-value proof (retainsNativeChains false) keeps no chains; ordinary validation has no supplied resources to reach.
        if (retainsNativeChains) traced = false;
        continue;
      }
      if (chain.stop !== null) traced = false;
      for (let index = 0; index < chain.length; index++) {
        const site = chain.site(index);
        if (site === undefined) traced = false;
        else if (site.uri !== null) resources.add(site.uri);
      }
    }
  }
  return Object.freeze({
    retainsNativeChains,
    used,
    resources: Object.freeze([...resources]),
    selfContained: traced && resources.size === 0,
  });
}

/** Built from detached data only, so no closure can reach the proof. */
function detached(
  text: string,
  names: ReadonlyMap<string, string>,
  bindings: ReadonlyMap<string, ProvenBindingRecord>,
  byOperation: ReadonlyMap<string, readonly ProvenBindingRecord[]>,
  references: NativeReferences,
): ProvenInterfaceView {
  return Object.freeze({
    text,
    references,
    operationIdentifiedBy: (name: string) => names.get(name),
    binding: (key: string) => bindings.get(key),
    operationBindings: (operation: string) =>
      byOperation.get(operation) ?? NONE,
  });
}

/**
 * Adapt a live proof. Throws for anything but a usable proof (SDK errors pass
 * through unchanged), when the proof breaks one of the assumptions above
 * (`proof-invariant`), and when binding or source data nests deeper than
 * MAX_DEPTH (RangeError `depth-limit`). Every owner it acquires is released
 * before it returns or throws; the caller keeps ownership of `proof` and
 * disposes it, at any time after this returns.
 */
export function interfaceView(proof: ConformantDocument): ProvenInterfaceView {
  requireProof(proof);
  // A copy, acquiring nothing; a released proof throws disposed-handle here, first.
  const text = UTF8.decode(proof.toBytes());
  const names = namespace(proof);
  const operations = [...new Set(names.values())];
  const kinds = new Map<string, string>();
  for (const { key, kind } of proof.sources() ?? []) kinds.set(key, kind);
  const sourceData = new Map<string, Json | undefined>();
  const bindings = new Map<string, ProvenBindingRecord>();
  for (const {
    key,
    operationKey: operation,
    sourceKey: source,
  } of proof.bindings() ?? []) {
    const kind = kinds.get(source);
    if (kind === undefined || names.get(operation) !== operation)
      invariant("a binding names an undeclared entry");
    const data = exact(() => proof.bindingData(key));
    if (!sourceData.has(source))
      sourceData.set(
        source,
        exact(() => proof.sourceData(source)),
      );
    bindings.set(
      key,
      Object.freeze({
        key,
        operation,
        source,
        kind,
        data,
        sourceData: sourceData.get(source),
      }),
    );
  }
  // The core's per-operation candidates, in the order Rust selection lists them.
  const byOperation = new Map<string, readonly ProvenBindingRecord[]>();
  for (const operation of operations) {
    const list = (
      proof.operationBindings(operation) ??
      invariant("an operation has no binding list")
    ).map(
      ({ key }) =>
        bindings.get(key) ??
        invariant("an operation lists an undeclared binding"),
    );
    if (list.length > 0) byOperation.set(operation, Object.freeze(list));
  }
  return detached(
    text,
    names,
    bindings,
    byOperation,
    nativeReferences(proof, operations),
  );
}
