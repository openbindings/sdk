/**
 * Candidate invocation entry: local binding and operation invocation, and
 * transparent delegation to a remote operation invoker over a host carrier.
 * Await the SDK’s shared initialize() before use. `interfaceView` adapts a ConformantDocument,
 * which the root entry produces after `initialize()`, into a routing view.
 */
export {
  Invocation,
  InvocationInput,
  InvocationOutput,
  InvocationControl,
  ProviderIo,
  invocationLimits,
  COMPLETE,
  errorOutcome,
} from "./invocation/channel.js";
export type {
  InvocationLimits,
  Outcome,
  OutputEvent,
  OutputFrame,
  WriteResult,
  AttemptScope,
  StartFn,
} from "./invocation/channel.js";
export { Json } from "./invocation/json.js";
export type { JsonKind, ScanFailure } from "./invocation/exact-json.js";
export {
  Context,
  ContextChallenge,
  InvocationError,
  SettledError,
  isBoundaryFailure,
} from "./invocation/errors.js";
export type {
  BoundaryFailure,
  BoundaryFailureKind,
} from "./invocation/errors.js";
export type { BindingRecord, InterfaceView } from "./invocation/document.js";
export { interfaceView } from "./invocation/proven.js";
export {
  DefaultOperationInvoker,
  invokeBinding,
  preflightBinding,
} from "./invocation/operation.js";
export type {
  Admission,
  BindingInvoker,
  BindingRequest,
  CanActOnKind,
  InvokeOptions,
  OperationAddress,
  OperationInvoker,
  OperationPreflight,
  OperationRequest,
  PreflightAnswer,
} from "./invocation/operation.js";
export type {
  Connect,
  FrameCarrier,
  FrameServerEnd,
  PreflightCarrier,
} from "./invocation/carrier.js";
export { RemoteOperationInvoker } from "./invocation/remote.js";
export type {
  RemoteInputEvidence,
  RemoteOptions,
} from "./invocation/remote.js";
export { serveOperationInvoker, servePreflight } from "./invocation/serve.js";
export type { ServeOptions } from "./invocation/serve.js";
