/**
 * Test-only barrel. Every production value is re-exported from the built SDK
 * (packages/typescript/dist/invocation), private modules included for
 * white-box cases; nothing here is reimplemented or copied. Only `loopback`
 * and `admitInterface` are test fixtures, defined in this directory.
 */
export {
  checkJson,
  isScanFailure,
  MAX_DEPTH,
  objectMembers,
  type JsonKind,
  type ScanFailure,
} from "../../../dist/invocation/exact-json.js";
export { Json, utf8Length } from "../../../dist/invocation/json.js";
export {
  Context,
  ContextChallenge,
  InvocationError,
  SettledError,
  isBoundaryFailure,
  type BoundaryFailure,
  type BoundaryFailureKind,
} from "../../../dist/invocation/errors.js";
export {
  COMPLETE,
  errorOutcome,
  Invocation,
  InvocationControl,
  InvocationInput,
  InvocationOutput,
  invocationLimits,
  POLL_CREDITS,
  ProviderIo,
  type AttemptScope,
  type InvocationLimits,
  type Outcome,
  type OutputEvent,
  type OutputFrame,
  type WriteResult,
} from "../../../dist/invocation/channel.js";
export type {
  BindingRecord,
  InterfaceView,
} from "../../../dist/invocation/document.js";
export {
  admitAddress,
  admitRequest,
  DefaultOperationInvoker,
  invokeBinding,
  preflightBinding,
  select,
  type Admission,
  type BindingInvoker,
  type BindingRequest,
  type CanActOnKind,
  type InvokeOptions,
  type OperationAddress,
  type OperationInvoker,
  type OperationPreflight,
  type OperationRequest,
  type PreflightAnswer,
} from "../../../dist/invocation/operation.js";
export {
  unlessAborted,
  type Connect,
  type FrameCarrier,
  type FrameServerEnd,
  type PreflightCarrier,
} from "../../../dist/invocation/carrier.js";
export {
  CLOSE_FRAME,
  decodeInputFrame,
  decodeOpenInput,
  decodeOutputFrame,
  decodePreflightResult,
  encodeOutputFrame,
  FRAME_SLACK,
} from "../../../dist/invocation/frames.js";
export {
  RemoteOperationInvoker,
  type RemoteInputEvidence,
  type RemoteOptions,
} from "../../../dist/invocation/remote.js";
export {
  serveOperationInvoker,
  servePreflight,
  type ServeOptions,
} from "../../../dist/invocation/serve.js";

// Emitted from Rust, not public.
export { unresolved } from "../../../dist/invocation/routing.js";

// Test fixtures, not production.
export {
  loopback,
  type LoopbackOptions,
  type LoopbackStats,
} from "./loopback.ts";
export { admitInterface } from "./routing.ts";
