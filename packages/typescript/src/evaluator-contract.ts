import type {
  PreparationFailure,
  PreparationLimits,
  ResolutionFailureKind,
  SchemaOrigin,
  ValueOutcome,
} from "./schema.js";

/** Original schema target selected by a query, or a structured resolution failure. */
export type SchemaQuery<T> =
  | {
      /** The query found its target. */ status: "located";
      /** Requested original node or target. */ target: T;
    }
  | {
      /** The query could not locate a target. */ status: "unresolved";
      /** Structured cause of the resolution failure. */ cause: ResolutionFailureKind;
      /** Original coordinate when known. */ origin: SchemaOrigin | null;
    };

/** A schema in one immutable original environment. Its queries use the Rust resolver and perform no acquisition. */
export interface EvaluatorSchemaNode {
  /** The OBI document or supplied external schema and the pointer from its root to this schema. */ readonly origin: SchemaOrigin;
  /** Effective resource dialect, or null for an invalid declaration. */ readonly dialect:
    | string
    | null;
  /** Base for references in this resource. */ readonly resourceBase:
    | {
        /** Anonymous document or invalid base. */ kind:
          | "document-resource"
          | "invalid";
      }
    | {
        /** A resolved named base. */ kind: "named";
        /** Resolved base identifier. */ uri: string;
      };
  /** Original resource root, or null for the anonymous document resource. Identifies the resource within this environment. */ readonly resourceRoot: SchemaOrigin | null;
  /** Exact JSON token text of this schema, preserving number spellings. */ value(): Promise<string>;
  /** Exact JSON text of the OBI document or supplied external schema containing this schema, even for a nested resource. This method does not look up an entry in the OBI sources map. */ source(): Promise<string>;
  /** Look up an indexed subschema at an exact relative JSON Pointer. */ subschema(
    pointer: string,
  ): Promise<SchemaQuery<EvaluatorSchemaNode>>;
  /** Resolve a URI from this original node under OpenBindings §7. */ resolve(
    reference: string,
  ): Promise<
    SchemaQuery<{
      /** Original static target in this environment. */ schema: EvaluatorSchemaNode;
      /** Dynamic anchor selected by name, or null. The evaluator owns dynamic scope. */ dynamicAnchor:
        | string
        | null;
    }>
  >;
  /** Find a dynamic anchor in this node's resource. A successful null means there is no such declaration. */ dynamicAnchor(
    name: string,
  ): Promise<SchemaQuery<EvaluatorSchemaNode | null>>;
}

/** Application validator in a dedicated worker. Only established verdicts may be returned. */
export interface SchemaValidator {
  /** Evaluate admitted exact JSON text under OpenBindings §5.5. An outcome-only failure has no problems and incomplete diagnostics. Detail changes diagnostics only. */
  evaluate(
    value: string,
    detail: "outcome" | "explain",
  ): ValueOutcome | Promise<ValueOutcome>;
}

/** Exports of an application-supplied evaluator module. Preparation judges no instance. */
export interface SchemaEvaluator {
  /** Prepare the original root under the supplied limits. Keep the local validator for repeated checks, or return a structured refusal. */
  prepare(
    root: EvaluatorSchemaNode,
    limits: Readonly<PreparationLimits>,
  ):
    | SchemaValidator
    | PreparationFailure
    | Promise<SchemaValidator | PreparationFailure>;
}
