import axios, { AxiosError, type AxiosInstance } from 'axios'
import { API_AUTH_MODE, API_BASE_URL } from '@/config'
import { getOidcAccessToken } from '@/composables/useAuth'
import type { ProblemDetails } from '@labweaver/client-sdk'
import { createClient, type Client } from '@labweaver/client-sdk/client'
import { client as defaultSdkClient } from '@labweaver/client-sdk/client.gen'
import type { ServerSentEventsOptions, ServerSentEventsResult } from '@labweaver/client-sdk/core/serverSentEvents.gen'
import { REQUEST_ID_HEADER, rememberHeaderRequestId } from './requestId'
import { consentRevision, isConsentRefusal, reportConsentRequired, waitForConsent } from './consent'
import { isAccountDisabledRefusal, reportAccountDisabled } from './accountDisabled'
import {
  IdentityWaitInterrupted,
  identityReadPending,
  identityReadsSettled,
  reportSessionRejected,
  sessionActor,
  sessionActorInDoubt,
  sessionCredentialVersion,
  sessionEpoch,
  sessionEpochSignal,
} from './session'
export type AccessTokenProvider = () => Promise<string | undefined>
export interface CsrfToken {
  token: string
  actorId: string
}
export interface CsrfTokenRequest {
  signal: AbortSignal
  deadline: number
}
export type CsrfTokenProvider = (request: CsrfTokenRequest) => Promise<CsrfToken | undefined>
export type LabWeaverApiAuthentication =
  | { mode: 'bearer'; accessToken: AccessTokenProvider }
  | { mode: 'bff'; csrfToken?: CsrfTokenProvider }
export interface LabWeaverApiClientOptions {
  baseUrl: string
  authentication: LabWeaverApiAuthentication
  timeoutMilliseconds?: number
}
export type LabWeaverClientDiagnostic =
  | 'LW_SDK_CONFIGURATION_INVALID'
  | 'LW_SDK_AUTH_TOKEN_UNAVAILABLE'
  | 'LW_SDK_PROBLEM_INVALID'
  | 'LW_SDK_REQUEST_CANCELLED'
  | 'LW_SDK_REQUEST_TIMEOUT'
  | 'LW_SDK_TRANSPORT_FAILED'
  | 'LW_SDK_SESSION_CHANGED'
  | 'LW_SDK_IDENTITY_UNCONFIRMED'
export class LabWeaverApiError extends Error {
  readonly diagnosticCode: LabWeaverClientDiagnostic | string
  readonly problem?: ProblemDetails
  constructor(diagnosticCode: LabWeaverClientDiagnostic | string, message: string, problem?: ProblemDetails) {
    super(message)
    this.name = 'LabWeaverApiError'
    this.diagnosticCode = diagnosticCode
    this.problem = problem
  }
}
function normalizedBaseUrl(value: string): string {
  const raw = value.trim()
  if (raw === '/') return ''
  const trimmed = raw.replace(/\/+$/, '')
  if (!trimmed || trimmed.endsWith('/api/v1')) {
    throw new LabWeaverApiError(
      'LW_SDK_CONFIGURATION_INVALID',
      'Public API base URL must identify the origin, not repeat the /api/v1 contract prefix.',
    )
  }
  return trimmed
}
function isProblemDetails(value: unknown): value is ProblemDetails {
  if (!value || typeof value !== 'object') return false
  const problem = value as Record<string, unknown>
  return (
    typeof problem.type === 'string' &&
    typeof problem.title === 'string' &&
    typeof problem.status === 'number' &&
    problem.status >= 400 &&
    problem.status <= 599 &&
    typeof problem.detail === 'string' &&
    typeof problem.instance === 'string' &&
    typeof problem.diagnosticCode === 'string' &&
    /^LW_[A-Z0-9_]+$/.test(problem.diagnosticCode) &&
    typeof problem.requestId === 'string' &&
    typeof problem.retryable === 'boolean'
  )
}
function isUnsafeMethod(method: string | undefined): boolean {
  return !['get', 'head', 'options'].includes((method ?? 'get').toLowerCase())
}
function createBffCsrfTokenProvider(baseUrl: string, timeout: number): CsrfTokenProvider {
  let cached: { csrf: CsrfToken; expiresAt: number; version: string } | undefined
  let inFlight: { csrf: Promise<CsrfToken>; version: string; abort: AbortController; waiters: number } | undefined
  function lookUp(version: string) {
    const abort = new AbortController()
    const csrf = axios
      .get('/api/v1/auth/csrf', {
        baseURL: baseUrl,
        timeout,
        signal: abort.signal,
        withCredentials: true,
        headers: { Accept: 'application/json, application/problem+json' },
      })
      .then((response) => {
        const body = response.data as Record<string, unknown>
        const expiresAt = typeof body.expiresAt === 'string' ? Date.parse(body.expiresAt) : Number.NaN
        if (
          typeof body.csrfToken !== 'string' || !body.csrfToken ||
          typeof body.actorId !== 'string' || !body.actorId ||
          !Number.isFinite(expiresAt)
        ) {
          throw new LabWeaverApiError('LW_SDK_PROBLEM_INVALID', 'The BFF returned an invalid CSRF response.')
        }
        const issued = { token: body.csrfToken, actorId: body.actorId }
        if (sessionCredentialVersion() === version) cached = { csrf: issued, expiresAt, version }
        return issued
      })
      .finally(() => {
        if (inFlight === lookup) inFlight = undefined
      })
    const lookup = { csrf, version, abort, waiters: 0 }
    inFlight = lookup
    return lookup
  }
  return async ({ signal }) => {
    const version = sessionCredentialVersion()
    if (cached?.version === version && cached.expiresAt - Date.now() > 30_000) return cached.csrf
    const lookup = inFlight?.version === version ? inFlight : lookUp(version)
    lookup.waiters += 1
    return new Promise<CsrfToken>((resolve, reject) => {
      let waiting = true
      const leave = () => {
        waiting = false
        signal.removeEventListener('abort', stop)
        lookup.waiters -= 1
      }
      const stop = () => {
        if (!waiting) return
        leave()
        if (lookup.waiters === 0) {
          lookup.abort.abort()
          if (inFlight === lookup) inFlight = undefined
        }
        reject(new LabWeaverApiError('LW_SDK_REQUEST_CANCELLED', 'The CSRF token lookup was abandoned.'))
      }
      signal.addEventListener('abort', stop)
      if (signal.aborted) stop()
      lookup.csrf.then(
        (csrf) => {
          if (!waiting) return
          leave()
          resolve(csrf)
        },
        (error: unknown) => {
          if (!waiting) return
          leave()
          reject(error)
        },
      )
    })
  }
}
class CallStart {
  readonly consent = consentRevision.value
  constructor(readonly epoch: number, readonly startedAt: number, readonly resumed = false) {
    Object.freeze(this)
  }
}
const CALL_START = 'labweaverCallStart'
function callStartOf(config: object): CallStart | undefined {
  const start = (config as Record<string, unknown>)[CALL_START]
  return start instanceof CallStart ? start : undefined
}
const REQUEST_METHODS = ['connect', 'delete', 'get', 'head', 'options', 'patch', 'post', 'put', 'trace', 'request'] as const
function stampCallStart(client: Client): void {
  const methods = client as unknown as Record<(typeof REQUEST_METHODS)[number], (options: Record<string, unknown>) => unknown>
  for (const method of REQUEST_METHODS) {
    const send = methods[method]
    methods[method] = (options) => send({ ...options, [CALL_START]: new CallStart(sessionEpoch.value, Date.now()) })
  }
}
function isSessionRejection(error: AxiosError): boolean {
  const status = error.response?.status
  const problem = error.response?.data
  if (status === 401) return !isAccountDisabledRefusal(status, problem)
  return status === 403 && isProblemDetails(problem) && problem.diagnosticCode === 'LW_AUTH_CSRF_REJECTED'
}
const requestEpochs = new WeakMap<object, number>()
function startedInEarlierSession(config: object | undefined): boolean {
  const started = config ? requestEpochs.get(config) : undefined
  return started !== undefined && started !== sessionEpoch.value
}
function sessionChanged(): LabWeaverApiError {
  return new LabWeaverApiError(
    'LW_SDK_SESSION_CHANGED',
    'The signed-in session changed; the result of a request started by the previous session was discarded.',
  )
}
export function decodeProblemDetails(error: unknown): ProblemDetails | undefined {
  if (error instanceof LabWeaverApiError) return error.problem
  if (!axios.isAxiosError(error)) return undefined
  return isProblemDetails(error.response?.data) ? error.response.data : undefined
}
function identityUnconfirmed(): LabWeaverApiError {
  const refused = new LabWeaverApiError('LW_SDK_IDENTITY_UNCONFIRMED', 'The signed-in actor could not be confirmed; the write was not sent.')
  Object.assign(refused, { response: { data: { diagnosticCode: refused.diagnosticCode, detail: refused.message, retryable: false } } })
  return refused
}
function writeWaits(config: { timeout?: number; signal?: unknown }, startedAt: number) {
  const timeout = typeof config.timeout === 'number' && config.timeout > 0 ? config.timeout : undefined
  const deadline = timeout === undefined ? Number.POSITIVE_INFINITY : startedAt + timeout
  const stopped = new AbortController()
  let reason: 'timeout' | 'cancelled' | undefined
  const stop = (why: 'timeout' | 'cancelled') => {
    if (reason) return
    reason = why
    stopped.abort()
  }
  const caller = config.signal as Pick<AbortSignal, 'aborted'> & Partial<Pick<AbortSignal, 'addEventListener' | 'removeEventListener'>> | undefined
  const cancel = () => stop('cancelled')
  let timer: ReturnType<typeof setTimeout> | undefined
  if (caller?.aborted) cancel()
  else caller?.addEventListener?.('abort', cancel)
  if (Number.isFinite(deadline)) {
    const remaining = deadline - Date.now()
    if (remaining <= 0) stop('timeout')
    else timer = setTimeout(() => stop('timeout'), remaining)
  }
  const interrupted = () => reason === 'timeout'
    ? new LabWeaverApiError('LW_SDK_REQUEST_TIMEOUT', 'The API request timed out before it was sent.')
    : new LabWeaverApiError('LW_SDK_REQUEST_CANCELLED', 'The API request was cancelled before it was sent.')
  const until = <T>(work: () => Promise<T>): Promise<T> => {
    if (stopped.signal.aborted) return Promise.reject(interrupted())
    return new Promise<T>((resolve, reject) => {
      let settled = false
      const settle = (outcome: () => void) => {
        if (settled) return
        settled = true
        stopped.signal.removeEventListener('abort', onStop)
        outcome()
      }
      const onStop = () => settle(() => reject(interrupted()))
      stopped.signal.addEventListener('abort', onStop)
      let pending: Promise<T>
      try {
        pending = work()
      } catch (error) {
        settle(() => reject(error))
        return
      }
      pending.then(
        (value) => settle(() => resolve(value)),
        (error: unknown) => settle(() => reject(stopped.signal.aborted || error instanceof IdentityWaitInterrupted ? interrupted() : error)),
      )
    })
  }
  return {
    signal: stopped.signal,
    deadline,
    until,
    dispose() {
      clearTimeout(timer)
      caller?.removeEventListener?.('abort', cancel)
    },
  }
}
function assertWriteStillAuthorized(initiatingEpoch: number, csrfActor: string): void {
  if (sessionEpoch.value !== initiatingEpoch) throw sessionChanged()
  if (identityReadPending() || sessionActorInDoubt.value) throw identityUnconfirmed()
  const confirmedActor = sessionActor()
  if (confirmedActor === undefined) throw identityUnconfirmed()
  if (csrfActor !== confirmedActor) {
    reportSessionRejected()
    throw sessionChanged()
  }
}
function attachAuthInterceptor(instance: AxiosInstance, authentication: LabWeaverApiAuthentication): void {
  const csrfToken =
    authentication.mode === 'bff'
      ? (authentication.csrfToken ?? createBffCsrfTokenProvider(instance.defaults.baseURL ?? '', instance.defaults.timeout as number))
      : undefined
  instance.interceptors.request.use(async (config) => {
    const start = callStartOf(config)
    const unsafe = isUnsafeMethod(config.method)
    if (csrfToken && unsafe && !start) {
      throw new LabWeaverApiError('LW_SDK_CONFIGURATION_INVALID', 'A write must be started through a LabWeaver SDK client.')
    }
    const initiatingEpoch = start?.epoch ?? sessionEpoch.value
    requestEpochs.set(config, initiatingEpoch)
    if (startedInEarlierSession(config)) throw sessionChanged()
    if (authentication.mode === 'bearer') {
      const token = await authentication.accessToken()
      if (!token) {
        throw new LabWeaverApiError('LW_SDK_AUTH_TOKEN_UNAVAILABLE', 'A current OIDC bearer token is required.')
      } else {
        config.headers.Authorization = `Bearer ${token}`
      }
    } else if (csrfToken && start && unsafe) {
      const waits = writeWaits(config, start.startedAt)
      let csrf: CsrfToken | undefined
      try {
        await waits.until(() => identityReadsSettled({ signal: waits.signal }))
        if (sessionActorInDoubt.value) throw identityUnconfirmed()
        csrf = await waits.until(() => csrfToken({ signal: waits.signal, deadline: waits.deadline }))
      } finally {
        waits.dispose()
      }
      if (!csrf) {
        throw new LabWeaverApiError('LW_SDK_AUTH_TOKEN_UNAVAILABLE', 'A current BFF CSRF token is required.')
      }
      const csrfActor = csrf.actorId
      config.headers['X-CSRF-Token'] = csrf.token
      const realAdapter = axios.getAdapter(config.adapter ?? axios.defaults.adapter)
      config.adapter = (dispatched) => {
        assertWriteStillAuthorized(initiatingEpoch, csrfActor)
        return realAdapter(dispatched)
      }
    }
    if (startedInEarlierSession(config)) throw sessionChanged()
    return config
  })
}
// Only ordinary SDK JSON reads can be resumed. Do not hold policy/identity
// reads behind the very dialog that needs them, or replay commands/downloads.
function recoverableRead(error: AxiosError) {
  const config = error.config
  if (config?.method !== 'get' || config.responseType !== 'json' || config.data != null) return false
  const path = config.url?.split('?', 1)[0]
  return path?.startsWith('/api/v1/') && !/^\/api\/v1\/(?:auth|me|policies|site)(?:\/|$)/.test(path)
}
function attachResponseInterceptor(instance: AxiosInstance, sessionRejected?: () => void): void {
  instance.interceptors.response.use(
    (response) => (startedInEarlierSession(response.config) ? Promise.reject(sessionChanged()) : response),
    async (error: unknown) => {
      if (error instanceof LabWeaverApiError) return Promise.reject(error)
      if (!axios.isAxiosError(error)) {
        return Promise.reject(new LabWeaverApiError('LW_SDK_TRANSPORT_FAILED', 'The API transport failed.'))
      }
      if (startedInEarlierSession(error.config)) return Promise.reject(sessionChanged())
      if (sessionRejected && isSessionRejection(error)) sessionRejected()
      if (isConsentRefusal(error.response?.status, error.response?.data)) {
        const config = error.config
        const start = config && callStartOf(config)
        if (start && config && !start.resumed && recoverableRead(error)) {
          const accepted = await waitForConsent(start.consent, config.signal)
          if (startedInEarlierSession(config)) throw sessionChanged()
          if (config.signal?.aborted) throw new LabWeaverApiError('LW_SDK_REQUEST_CANCELLED', 'The read was cancelled while awaiting consent.')
          if (accepted) {
            // Return to the original caller (and its existing stale-result guards).
            // Go through authentication again, still pinned to the original epoch.
            const retry = { ...config, [CALL_START]: new CallStart(start.epoch, Date.now(), true) }
            return instance.request(retry)
          }
        } else if (!start?.resumed) {
          reportConsentRequired(start?.consent)
        }
      }
      if (axios.isCancel(error) || error.code === AxiosError.ERR_CANCELED) {
        return Promise.reject(new LabWeaverApiError('LW_SDK_REQUEST_CANCELLED', 'The API request was cancelled.'))
      }
      if (error.code === AxiosError.ECONNABORTED) {
        return Promise.reject(new LabWeaverApiError('LW_SDK_REQUEST_TIMEOUT', 'The API request timed out.'))
      }
      const headers = error.response?.headers as { get?: (name: string) => unknown; [name: string]: unknown } | undefined
      const headerValue = typeof headers?.get === 'function' ? headers.get(REQUEST_ID_HEADER) : headers?.[REQUEST_ID_HEADER]
      rememberHeaderRequestId(error, headerValue)
      rememberHeaderRequestId(error.response?.data, headerValue)
      const body: unknown = error.response?.data
      if (isAccountDisabledRefusal(error.response?.status, body)) {
        const fromBody = body && typeof body === 'object' && 'requestId' in body && typeof body.requestId === 'string' && body.requestId ? body.requestId : undefined
        reportAccountDisabled(fromBody ?? (typeof headerValue === 'string' && headerValue ? headerValue : undefined))
      }
      return Promise.reject(error)
    },
  )
}
export function createLabWeaverApiClient(options: LabWeaverApiClientOptions): Client {
  const timeout = options.timeoutMilliseconds ?? 30_000
  if (!Number.isSafeInteger(timeout) || timeout <= 0 || timeout > 120_000) {
    throw new LabWeaverApiError('LW_SDK_CONFIGURATION_INVALID', 'API timeout must be between 1 and 120000 ms.')
  }
  const baseUrl = normalizedBaseUrl(options.baseUrl)
  const instance = axios.create({
    baseURL: baseUrl,
    timeout,
    withCredentials: options.authentication.mode === 'bff',
    headers: { Accept: 'application/json, application/problem+json' },
  })
  const { authentication } = options
  attachAuthInterceptor(instance, authentication)
  attachResponseInterceptor(instance, authentication.mode === 'bff' ? reportSessionRejected : undefined)
  const client = createClient({
    axios: instance,
    baseURL: baseUrl,
    timeout,
  })
  stampCallStart(client)
  guardStreams(client, authentication.mode === 'bearer' ? authentication.accessToken : undefined)
  return client
}
type StreamOptions = Parameters<Client['sse']['get']>[0] & Pick<ServerSentEventsOptions, 'fetch' | 'sseSleepFn'>
type OpenStream = (options: StreamOptions) => Promise<ServerSentEventsResult>
function guardStreams(client: Client, accessToken?: AccessTokenProvider): void {
  const sse = client.sse as Record<keyof Client['sse'], OpenStream>
  for (const method of Object.keys(sse) as (keyof Client['sse'])[]) {
    const open = sse[method]
    sse[method] = async (options) => {
      const epochEnded = sessionEpochSignal()
      const currentBearer = async () => {
        const token = accessToken ? await accessToken() : undefined
        if (accessToken && !token) {
          throw new LabWeaverApiError('LW_SDK_AUTH_TOKEN_UNAVAILABLE', 'A current OIDC bearer token is required.')
        }
        if (epochEnded.aborted) throw sessionChanged()
        return token
      }
      let openingBearer = await currentBearer()
      const stopped = new AbortController()
      const callerSignal = options.signal ?? undefined
      let wakeFromBackoff: (() => void) | undefined
      const stop = () => {
        callerSignal?.removeEventListener?.('abort', stop)
        epochEnded.removeEventListener('abort', stop)
        stopped.abort()
        wakeFromBackoff?.()
      }
      if (callerSignal?.aborted || epochEnded.aborted) {
        stop()
      } else {
        callerSignal?.addEventListener?.('abort', stop)
        epochEnded.addEventListener('abort', stop)
      }
      const backoff = (ms: number) => new Promise<void>((resolve) => {
        const timer = setTimeout(() => {
          wakeFromBackoff = undefined
          resolve()
        }, ms)
        wakeFromBackoff = () => {
          clearTimeout(timer)
          wakeFromBackoff = undefined
          resolve()
        }
      })
      const { stream } = await open({
        ...options,
        signal: stopped.signal,
        onSseEvent: options.onSseEvent && ((event) => {
          if (!stopped.signal.aborted) options.onSseEvent?.(event)
        }),
        sseSleepFn: async (ms) => {
          if (!stopped.signal.aborted) await (options.sseSleepFn ?? backoff)(ms)
        },
        fetch: async (input, init) => {
          try {
            if (epochEnded.aborted) throw sessionChanged()
            const bearer = openingBearer ?? (await currentBearer())
            openingBearer = undefined
            const request = new Request(input, init)
            if (bearer) request.headers.set('Authorization', `Bearer ${bearer}`)
            return await (options.fetch ?? globalThis.fetch)(request)
          } catch (error) {
            if (error instanceof LabWeaverApiError) stop()
            throw error
          }
        },
      }).catch((error: unknown) => {
        stop()
        throw error
      })
      const close = async (): Promise<IteratorResult<unknown, void>> => {
        stop()
        await stream.return(undefined)
        return { done: true, value: undefined }
      }
      const advance = async (step: () => Promise<IteratorResult<unknown, void>>) => {
        try {
          const result = await step()
          return result.done || stopped.signal.aborted ? close() : result
        } catch (error) {
          await close()
          throw error
        }
      }
      const delivered: AsyncGenerator<unknown, void, unknown> = {
        next: async () => (stopped.signal.aborted ? close() : advance(() => stream.next())),
        return: close,
        async throw(error: unknown) {
          if (stopped.signal.aborted) {
            await close()
            throw error
          }
          return advance(() => stream.throw(error))
        },
        [Symbol.asyncIterator]() {
          return this
        },
      }
      return { stream: delivered }
    }
  }
}
export const apiClient = createLabWeaverApiClient({
  baseUrl: API_BASE_URL,
  authentication:
    API_AUTH_MODE === 'bff'
      ? { mode: 'bff' }
      : { mode: 'bearer', accessToken: getOidcAccessToken },
})
const sdkTransport: AxiosInstance = axios.create({
  baseURL: '',
  timeout: 30_000,
  withCredentials: API_AUTH_MODE === 'bff',
  headers: { Accept: 'application/json, application/problem+json' },
})
attachAuthInterceptor(
  sdkTransport,
  API_AUTH_MODE === 'bff'
    ? { mode: 'bff' }
    : { mode: 'bearer', accessToken: getOidcAccessToken },
)
attachResponseInterceptor(sdkTransport, API_AUTH_MODE === 'bff' ? reportSessionRejected : undefined)
export async function initializeSdkClient(): Promise<void> {
  defaultSdkClient.setConfig({
    axios: sdkTransport,
    baseURL: '',
  })
  stampCallStart(defaultSdkClient)
  guardStreams(defaultSdkClient, API_AUTH_MODE === 'bearer' ? getOidcAccessToken : undefined)
}
export async function healthCheck(options?: { timeout?: number }): Promise<{ ok: boolean; status: number }> {
  const controller = new AbortController()
  const timeout = options?.timeout ?? 5000
  const timer = setTimeout(() => controller.abort(), timeout)
  try {
    const response = await fetch('/health/live', { signal: controller.signal, cache: 'no-store' })
    return { ok: response.ok, status: response.status }
  } finally {
    clearTimeout(timer)
  }
}
