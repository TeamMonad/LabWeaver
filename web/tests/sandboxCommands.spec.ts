import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import {
  isDefiniteAnswer,
  prepareSandboxCreate,
  prepareSandboxExecution,
  readPendingCreate,
  settleSandboxCreate,
  settleSandboxExecution,
} from '@/utils/sandboxCommands'
import { syncPendingCommandOwner } from '@/utils/pendingCommands'

const ACTOR = 'actor-1'
const PROJECT = '0198f3a4-0000-7000-8000-00000000000a'
const draft = { projectId: PROJECT, profile: 'python-data' }
const transportError = { isAxiosError: true, message: 'Network Error' }
const serverError = { status: 503, diagnosticCode: 'LW_CLUSTER_UNAVAILABLE', detail: 'down', requestId: 'r', retryable: true }
const conflict = { status: 409, diagnosticCode: 'LW_CONFLICT', detail: 'Active binding configuration differs', requestId: 'r', retryable: false }

describe('Sandbox create retries', () => {
  beforeEach(() => {
    window.sessionStorage.clear()
    syncPendingCommandOwner(null)
  })
  afterEach(() => syncPendingCommandOwner(null))

  it('generates a ui:<uuid> externalSessionId and reuses it and the key when the same form is retried after a lost answer', () => {
    const first = prepareSandboxCreate(ACTOR, draft)
    expect(first.body.externalSessionId).toMatch(/^ui:[0-9a-f-]{36}$/)
    expect(first.retry).toBe(false)
    settleSandboxCreate(ACTOR, PROJECT, first.idempotencyKey, transportError)

    const retry = prepareSandboxCreate(ACTOR, { ...draft })
    expect(retry.retry).toBe(true)
    expect(retry.idempotencyKey).toBe(first.idempotencyKey)
    expect(retry.body.externalSessionId).toBe(first.body.externalSessionId)
  })

  it('keeps the externalSessionId across a page reload while the outcome is unknown', () => {
    const first = prepareSandboxCreate(ACTOR, draft)
    settleSandboxCreate(ACTOR, PROJECT, first.idempotencyKey, serverError)
    // Session storage survives a reload of the same tab; memory state does not matter here.
    expect(readPendingCreate(ACTOR, PROJECT)?.data.externalSessionId).toBe(first.body.externalSessionId)
    expect(prepareSandboxCreate(ACTOR, draft).body.externalSessionId).toBe(first.body.externalSessionId)
  })

  it('keeps the externalSessionId but sends a new key when the retried form changed', () => {
    const first = prepareSandboxCreate(ACTOR, draft)
    settleSandboxCreate(ACTOR, PROJECT, first.idempotencyKey, transportError)

    const changed = prepareSandboxCreate(ACTOR, { ...draft, idleTimeoutSeconds: 600 })
    expect(changed.retry).toBe(false)
    expect(changed.idempotencyKey).not.toBe(first.idempotencyKey)
    // The earlier attempt may have created a sandbox under this id; the server answers 409 instead of a second one.
    expect(changed.body.externalSessionId).toBe(first.body.externalSessionId)
  })

  it('starts a new externalSessionId only after the server answered definitively', () => {
    const first = prepareSandboxCreate(ACTOR, draft)
    settleSandboxCreate(ACTOR, PROJECT, first.idempotencyKey, undefined)
    expect(readPendingCreate(ACTOR, PROJECT)).toBeNull()
    const next = prepareSandboxCreate(ACTOR, draft)
    expect(next.body.externalSessionId).not.toBe(first.body.externalSessionId)

    settleSandboxCreate(ACTOR, PROJECT, next.idempotencyKey, conflict)
    expect(readPendingCreate(ACTOR, PROJECT)).toBeNull()
  })

  it('does not share a pending create between accounts', () => {
    const first = prepareSandboxCreate(ACTOR, draft)
    syncPendingCommandOwner('actor-2')
    const other = prepareSandboxCreate('actor-2', draft)
    expect(other.body.externalSessionId).not.toBe(first.body.externalSessionId)
    expect(other.retry).toBe(false)
  })

  it('treats only answered client errors and successes as definite', () => {
    expect(isDefiniteAnswer(undefined)).toBe(true)
    expect(isDefiniteAnswer(conflict)).toBe(true)
    expect(isDefiniteAnswer(serverError)).toBe(false)
    expect(isDefiniteAnswer(transportError)).toBe(false)
  })
})

describe('Sandbox execute retries', () => {
  const SANDBOX = '0198f3a4-0000-7000-8000-00000000000b'
  beforeEach(() => {
    window.sessionStorage.clear()
    syncPendingCommandOwner(null)
  })

  it('reuses the executionId and key for the same command so it runs at most once', () => {
    const request = { argv: ['python', 'a.py'], cwd: '/workspace', timeoutSeconds: 120 }
    const first = prepareSandboxExecution(ACTOR, SANDBOX, request)
    expect(first.body.executionId).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-7/)
    settleSandboxExecution(ACTOR, SANDBOX, first.idempotencyKey, transportError)
    const retry = prepareSandboxExecution(ACTOR, SANDBOX, { ...request })
    expect(retry.idempotencyKey).toBe(first.idempotencyKey)
    expect(retry.body.executionId).toBe(first.body.executionId)

    settleSandboxExecution(ACTOR, SANDBOX, retry.idempotencyKey, undefined)
    const next = prepareSandboxExecution(ACTOR, SANDBOX, request)
    expect(next.body.executionId).not.toBe(first.body.executionId)
  })
})
