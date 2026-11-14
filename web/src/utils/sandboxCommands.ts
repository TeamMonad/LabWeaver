import type { CreateExecution, CreateSandboxWritable } from '@labweaver/client-sdk'
import { extractProblemDetails } from '@/types/async'
import { idempotencyKey, newUuidV7 } from '@/utils/format'
import { clearPendingCommand, readPendingCommand, writePendingCommand } from '@/utils/pendingCommands'
import { secretFingerprint } from '@/utils/sandboxEnv'

/**
 * Unconfirmed Sandbox writes keep their identity across retries and page
 * reloads, so a lost response never turns into a second sandbox or a second
 * run of the same command.
 *
 * - Create: the client generates `ui:<uuid>` as externalSessionId. It stays
 *   until the server answers definitively. Retrying the same form reuses the
 *   same Idempotency-Key (the server replays the original answer); a changed
 *   form gets a new key but keeps the externalSessionId, so a sandbox the
 *   earlier attempt may have created is reported (409 with its actual
 *   configuration) instead of a second one being created.
 * - Execute: the same command text reuses its Idempotency-Key and its
 *   client-generated executionId, so the server runs it at most once.
 */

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
  /** The command repeats an unconfirmed attempt with the same content. */
  retry: boolean
}

function createScope(projectId: string) {
  return `sandbox-create:${projectId}`
}

function executeScope(sandboxId: string) {
  return `sandbox-execute:${sandboxId}`
}

/** Canonical JSON with sorted keys and without undefined members, so equal forms compare equal. */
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

/**
 * The pending fingerprint is stored in sessionStorage, so `secretEnv` values
 * enter it only as SHA-256 digests; the plaintext stays in the request body.
 */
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

/**
 * The server decided the request: it answered with a result or with a client
 * error. Transport failures, timeouts, writes that were never sent and 5xx
 * answers leave the outcome open, so the next attempt must reuse the identity.
 */
export function isDefiniteAnswer(error: unknown): boolean {
  if (error === undefined || error === null) return true
  const status = extractProblemDetails(error)?.status
  return typeof status === 'number' && status >= 400 && status < 500
}

/** The create attempt of this project whose outcome is still open, if any. */
export function readPendingCreate(actorId: string, projectId: string) {
  return readPendingCommand<CreateCommandData>(actorId, createScope(projectId))
}

export function settleSandboxCreate(actorId: string, projectId: string, key: string, error: unknown) {
  if (isDefiniteAnswer(error)) clearPendingCommand(actorId, createScope(projectId), key)
}

export function settleSandboxExecution(actorId: string, sandboxId: string, key: string, error: unknown) {
  if (isDefiniteAnswer(error)) clearPendingCommand(actorId, executeScope(sandboxId), key)
}
