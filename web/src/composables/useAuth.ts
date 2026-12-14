import { ref, computed, watch } from 'vue'
import type { User, UserManager } from 'oidc-client-ts'
import type { AuthSession, CsrfTokenResponseSchema, LogoutBrowserSessionResponse } from '@labweaver/client-sdk'
import { API_AUTH_MODE, DIRECT_OIDC_ENABLED, OIDC_CONFIG } from '@/config'
import { accountDisabled, isAccountDisabledRefusal, reportAccountDisabled } from '@/api/accountDisabled'
import {
  identityReadPending,
  identityReadsSettled,
  markSessionActorUnknown,
  recordSessionActor,
  registerSessionConfirmation,
  reportSessionRejected,
  resolveSessionActorDoubt,
  sessionActor,
  sessionActorConfirming,
  sessionActorInDoubt,
  sessionEpoch,
  trackIdentityRead,
} from '@/api/session'
import { actorIdFromProfile, navigateTopLevel } from '@/utils/navigation'
import { syncPendingCommandOwner } from '@/utils/pendingCommands'
interface BffUser {
  expired: boolean
  profile: {
    actor_id: string
    roles: string[]
  }
}
type CurrentUser = User | BffUser
let userManagerPromise: Promise<UserManager | null> | null = null
function getUserManager(): Promise<UserManager | null> {
  if (!(API_AUTH_MODE === 'bearer' && DIRECT_OIDC_ENABLED)) return Promise.resolve(null)
  if (!userManagerPromise) {
    userManagerPromise = import('oidc-client-ts').then(({ UserManager, WebStorageStateStore }) =>
      new UserManager({
        ...OIDC_CONFIG,
        userStore: new WebStorageStateStore({ store: window.localStorage }),
      }),
    )
  }
  return userManagerPromise
}
const user = ref<CurrentUser | null>(null)
const isLoading = ref(false)
const error = ref<Error | null>(null)
watch(() => actorIdFromProfile(user.value?.profile), (actorId) => {
  if (actorId) syncPendingCommandOwner(actorId)
  if (!actorId) return
  recordSessionActor(actorId)
}, { flush: 'sync' })
watch(() => user.value?.expired === true, (expired) => {
  recordSessionActor(expired ? null : actorIdFromProfile(user.value?.profile))
}, { flush: 'sync' })
function confirmSignedOut() {
  user.value = null
  syncPendingCommandOwner(null)
  recordSessionActor(null)
}
type TopLevelNavigate = (url: string) => void
const SESSION_EXPIRED_MESSAGE = '登录已失效，请重新登录'
function sessionExpiredError(diagnostic: string): Error {
  const error = new Error(SESSION_EXPIRED_MESSAGE)
  Object.defineProperty(error, 'cause', { value: diagnostic, enumerable: false })
  return error
}
const LOGOUT_ACTOR_CHANGED = '此浏览器的登录账号已变化，未执行退出。请刷新页面后再操作。'
const LOGOUT_ACTOR_UNKNOWN = '暂时无法确认当前登录账号，本次退出没有执行。请稍后重试或刷新页面。'
const LOGOUT_UNREACHABLE = '暂时无法连接登录服务，本次退出没有执行。请检查网络后重试。'
const LOGOUT_TOKEN_INVALID = '暂时无法确认退出所需的安全令牌，本次退出没有执行。请稍后重试。'
function logoutRefused(message: string, cause: unknown): Error {
  const refused = new Error(message)
  Object.defineProperty(refused, 'cause', { value: cause, enumerable: false })
  return refused
}
async function logoutCsrf(response: Response): Promise<{ csrfToken: string; actorId: string }> {
  let body: unknown
  try {
    body = await response.json()
  } catch (failure) {
    throw logoutRefused(LOGOUT_TOKEN_INVALID, failure)
  }
  const csrf = (body && typeof body === 'object' ? body : {}) as Partial<Record<keyof CsrfTokenResponseSchema, unknown>>
  if (typeof csrf.csrfToken !== 'string' || !csrf.csrfToken || typeof csrf.actorId !== 'string' || !csrf.actorId) {
    throw logoutRefused(LOGOUT_TOKEN_INVALID, 'BFF returned an invalid CSRF response')
  }
  return { csrfToken: csrf.csrfToken, actorId: csrf.actorId }
}
export const SESSION_READ_TIMEOUT_MS = 15_000
function bffUser(session: AuthSession): BffUser {
  const expiresAt = Date.parse(session.expiresAt)
  if (!Number.isFinite(expiresAt)) throw new Error('BFF session returned an invalid expiry')
  return {
    expired: expiresAt <= Date.now(),
    profile: {
      actor_id: session.actor.actorId,
      roles: [...session.actor.roles],
    },
  }
}
async function readBffSession(): Promise<BffUser | null> {
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), SESSION_READ_TIMEOUT_MS)
  try {
    const response = await fetch('/api/v1/auth/session', {
      credentials: 'include',
      headers: { Accept: 'application/json, application/problem+json' },
      signal: controller.signal,
    })
    if (response.status === 401) {
      const body: unknown = await response.json().catch(() => null)
      if (!accountDisabled.value && isAccountDisabledRefusal(response.status, body)) {
        reportAccountDisabled(typeof body === 'object' && body !== null && 'requestId' in body && typeof body.requestId === 'string' ? body.requestId : undefined)
      }
      return null
    }
    if (!response.ok) throw new Error(`BFF session lookup failed with HTTP ${response.status}`)
    return bffUser(await response.json() as AuthSession)
  } finally {
    clearTimeout(timer)
  }
}
let latestSessionLoad: Promise<void> | undefined
function loadBffSession(): Promise<void> {
  const load: Promise<void> = readBffSession().then(
    (next) => {
      if (latestSessionLoad !== load) return latestSessionLoad
      if (next) user.value = next
      else confirmSignedOut()
      resolveSessionActorDoubt()
    },
    (error: unknown) => {
      if (latestSessionLoad !== load) return latestSessionLoad
      markSessionActorUnknown()
      throw error
    },
  )
  latestSessionLoad = load
  trackIdentityRead(load)
  return load
}
if (API_AUTH_MODE === 'bff') registerSessionConfirmation(loadBffSession)
async function signOutInitiatingActor(requireConfirmedSession: boolean): Promise<string> {
  const initiatingActor = sessionActor()
  const initiatingEpoch = sessionEpoch.value
  try {
    await identityReadsSettled({ timeoutMs: SESSION_READ_TIMEOUT_MS })
  } catch {
    throw new Error(LOGOUT_ACTOR_UNKNOWN)
  }
  if (sessionEpoch.value !== initiatingEpoch || sessionActor() !== initiatingActor) throw new Error(LOGOUT_ACTOR_CHANGED)
  if (!initiatingActor || (requireConfirmedSession && sessionActorInDoubt.value)) throw new Error(LOGOUT_ACTOR_UNKNOWN)
  const csrfResponse = await fetch('/api/v1/auth/csrf', {
    credentials: 'include',
    headers: { Accept: 'application/json, application/problem+json' },
  }).catch((failure: unknown) => {
    throw logoutRefused(LOGOUT_UNREACHABLE, failure)
  })
  if (csrfResponse.status === 401) {
    confirmSignedOut()
    resolveSessionActorDoubt()
    throw sessionExpiredError(`BFF CSRF lookup failed with HTTP ${csrfResponse.status}`)
  }
  if (!csrfResponse.ok) throw logoutRefused(LOGOUT_UNREACHABLE, `BFF CSRF lookup failed with HTTP ${csrfResponse.status}`)
  const csrf = await logoutCsrf(csrfResponse)
  if (sessionEpoch.value !== initiatingEpoch || sessionActor() !== initiatingActor) throw new Error(LOGOUT_ACTOR_CHANGED)
  if (csrf.actorId !== initiatingActor) {
    reportSessionRejected()
    throw new Error(LOGOUT_ACTOR_CHANGED)
  }
  if (identityReadPending() || (requireConfirmedSession && sessionActorInDoubt.value)) throw new Error(LOGOUT_ACTOR_UNKNOWN)
  const response = await fetch('/auth/logout', {
    method: 'POST',
    credentials: 'include',
    headers: {
      Accept: 'application/json, application/problem+json',
      'X-CSRF-Token': csrf.csrfToken,
    },
  })
  if (response.status === 401) {
    confirmSignedOut()
    resolveSessionActorDoubt()
    throw sessionExpiredError(`BFF logout failed with HTTP ${response.status}`)
  }
  if (!response.ok) throw new Error(`BFF logout failed with HTTP ${response.status}`)
  const logout = await response.json() as LogoutBrowserSessionResponse
  if (typeof logout.logoutUrl !== 'string' || !logout.logoutUrl) {
    throw new Error('BFF returned an invalid provider logout URL')
  }
  confirmSignedOut()
  resolveSessionActorDoubt()
  return logout.logoutUrl
}
export async function getOidcAccessToken(): Promise<string | undefined> {
  const manager = await getUserManager()
  if (!manager) return undefined
  const current = user.value && 'access_token' in user.value ? user.value : await manager.getUser()
  if (!current || current.expired || !current.access_token) return undefined
  user.value = current
  return current.access_token
}
export function useAuth(navigate: TopLevelNavigate = navigateTopLevel) {
  const isAuthenticated = computed(() => user.value?.expired === false && !sessionActorInDoubt.value)
  async function login() {
    if (API_AUTH_MODE === 'bff') {
      const remembered = window.sessionStorage.getItem('auth-return-to')
      const returnTo = remembered || `${window.location.pathname}${window.location.search}${window.location.hash}`
      navigate(`/auth/login?return_to=${encodeURIComponent(returnTo)}`)
      return
    }
    const manager = await getUserManager()
    if (!manager) {
      error.value = new Error('OIDC is not configured')
      return
    }
    isLoading.value = true
    error.value = null
    try {
      await manager.signinRedirect()
    } catch (err) {
      error.value = err instanceof Error ? err : new Error(String(err))
    } finally {
      isLoading.value = false
    }
  }
  async function handleCallback() {
    isLoading.value = true
    error.value = null
    try {
      if (API_AUTH_MODE === 'bff') await loadBffSession()
      else {
        const manager = await getUserManager()
        if (manager) user.value = await manager.signinRedirectCallback()
      }
    } catch (err) {
      error.value = err instanceof Error ? err : new Error(String(err))
    } finally {
      isLoading.value = false
    }
  }
  async function runLogout(requireConfirmedSession: boolean) {
    if (isLoading.value) return
    isLoading.value = true
    error.value = null
    try {
      if (API_AUTH_MODE === 'bff') {
        navigate(await signOutInitiatingActor(requireConfirmedSession))
      } else {
        const manager = await getUserManager()
        if (manager) {
          await manager.signoutRedirect()
          confirmSignedOut()
        }
      }
    } catch (err) {
      error.value = err instanceof Error ? err : new Error(String(err))
    } finally {
      isLoading.value = false
    }
  }
  async function loadUser() {
    isLoading.value = true
    error.value = null
    try {
      if (API_AUTH_MODE === 'bff') await loadBffSession()
      else {
        const manager = await getUserManager()
        if (manager) {
          const current = await manager.getUser()
          if (current) user.value = current
          else confirmSignedOut()
        }
      }
    } catch (err) {
      user.value = null
      error.value = err instanceof Error ? err : new Error(String(err))
    } finally {
      isLoading.value = false
    }
  }
  return {
    user,
    isLoading,
    isConfirming: sessionActorConfirming,
    identityUnknown: computed(() => sessionActorInDoubt.value),
    error,
    isAuthenticated,
    login,
    logout: () => runLogout(true),
    endBrowserSession: () => runLogout(false),
    handleCallback,
    loadUser,
  }
}
