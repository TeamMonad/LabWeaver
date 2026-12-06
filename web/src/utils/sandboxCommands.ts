import type { CreateExecution, CreateSandboxWritable } from '@labweaver/client-sdk'
import { extractProblemDetails } from '@/types/async'
import { idempotencyKey, newUuidV7 } from '@/utils/format'
import { clearPendingCommand, readPendingCommand, writePendingCommand } from '@/utils/pendingCommands'
import { secretFingerprint } from '@/utils/sandboxEnv'
export type CreateDraft = Omit<CreateSandboxWritable, 'externalSessionId'> & { projectId: string }
interface CreateCommandData {
  externalSessionId: string
}
interface ExecuteCommandData {
  executionId: string
}
export interface PreparedCommand<T> {
  idempotencyKey: string
  body: T
  retry: boolean
}
function createScope(projectId: string) {
  return `sandbox-create:${projectId}`
}
function executeScope(sandboxId: string) {
  return `sandbox-execute:${sandboxId}`
}
export function canonical(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonical).join(',')}]`
  if (value && typeof value === 'object') {
    const entries = Object.entries(value as Record<string, unknown>)
      .filter(([, member]) => member !== undefined)
      .sort(([left], [right]) => (left < right ? -1 : left > right ? 1 : 0))
    return `{${entries.map(([key, member]) => `${JSON.stringify(key)}:${canonical(member)}`).join(',')}}`
  }
  return JSON.stringify(value)
}
export function newExternalSessionId(): string {
  return `ui:${typeof crypto !== 'undefined' && 'randomUUID' in crypto ? crypto.randomUUID() : newUuidV7()}`
}
export function prepareSandboxCreate(actorId: string, draft: CreateDraft): PreparedCommand<CreateSandboxWritable> {
  const scope = createScope(draft.projectId)
  const fingerprint = canonical(draft.secretEnv ? { ...draft, secretEnv: secretFingerprint(draft.secretEnv) } : draft)
  const pending = readPendingCommand<CreateCommandData>(actorId, scope)
  if (pending && pending.fingerprint === fingerprint) {
    return { idempotencyKey: pending.idempotencyKey, body: { ...draft, externalSessionId: pending.data.externalSessionId }, retry: true }
  }
  const externalSessionId = pending?.data.externalSessionId ?? newExternalSessionId()
  const key = idempotencyKey()
  writePendingCommand<CreateCommandData>(actorId, scope, { fingerprint, idempotencyKey: key, data: { externalSessionId } })
  return { idempotencyKey: key, body: { ...draft, externalSessionId }, retry: false }
}
export function prepareSandboxExecution(
  actorId: string,
  sandboxId: string,
  request: Omit<CreateExecution, 'executionId'>,
): PreparedCommand<CreateExecution> {
  const scope = executeScope(sandboxId)
  const fingerprint = canonical(request)
  const pending = readPendingCommand<ExecuteCommandData>(actorId, scope)
  if (pending && pending.fingerprint === fingerprint) {
    return { idempotencyKey: pending.idempotencyKey, body: { ...request, executionId: pending.data.executionId }, retry: true }
  }
  const executionId = newUuidV7()
  const key = idempotencyKey()
  writePendingCommand<ExecuteCommandData>(actorId, scope, { fingerprint, idempotencyKey: key, data: { executionId } })
  return { idempotencyKey: key, body: { ...request, executionId }, retry: false }
}
export function isDefiniteAnswer(error: unknown): boolean {
  if (error === undefined || error === null) return true
  const status = extractProblemDetails(error)?.status
  return typeof status === 'number' && status >= 400 && status < 500
}
export function readPendingCreate(actorId: string, projectId: string) {
  return readPendingCommand<CreateCommandData>(actorId, createScope(projectId))
}
export function settleSandboxCreate(actorId: string, projectId: string, key: string, error: unknown) {
  if (isDefiniteAnswer(error)) clearPendingCommand(actorId, createScope(projectId), key)
}
export function settleSandboxExecution(actorId: string, sandboxId: string, key: string, error: unknown) {
  if (isDefiniteAnswer(error)) clearPendingCommand(actorId, executeScope(sandboxId), key)
}
