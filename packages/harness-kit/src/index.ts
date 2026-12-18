export { HarnessError } from "./core/index.js"
export type {
  Agent,
  ErrorCode,
  Harness,
  HarnessEvent,
  PermissionRequest,
  QuestionRequest,
  QuestionAnswer,
  SessionModels,
  Session,
  SessionOptions,
  SessionRef,
  Turn,
  TurnResult,
} from "./core/index.js"
export { createWorkerPool } from "./manager/workers.js"
export type { WorkerLease, WorkerPool } from "./manager/workers.js"
export { createSessionManager } from "./manager/index.js"
export type {
  AdapterName,
  ManagedSession,
  ManagedSessionOptions,
  SessionKey,
  SessionListener,
  SessionManager,
  SessionManagerOptions,
  SessionPolicy,
  SessionStore,
} from "./manager/types.js"
export type {
  ManagedProviderSession,
  OpenSession,
  ProviderManagerOptions,
  ProviderPolicy,
  ProviderRequest,
  ProviderSession,
  ProviderSessionManager,
  ProviderTypes,
  SessionActivity,
  SessionProvider,
  StopResult,
} from "./manager/provider-types.js"
