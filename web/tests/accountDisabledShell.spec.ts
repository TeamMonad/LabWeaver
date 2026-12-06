import { afterEach, describe, expect, it, vi } from 'vitest'
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { defineComponent, h } from 'vue'
import { createMemoryHistory, createRouter, type RouteRecordRaw } from 'vue-router'
import type * as Navigation from '@/utils/navigation'
// Loading the shell's graph once here moves the cold transform into file
// collection; each test re-imports it after vi.resetModules().
import '@/components/layout/AppShell.vue'

const listProjects = vi.hoisted(() => vi.fn())
const navigate = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', () => ({ listPlatformProjects: listProjects, getPlatformProject: vi.fn() }))
vi.mock('@/utils/navigation', async (importOriginal) => ({ ...(await importOriginal<typeof Navigation>()), navigateTopLevel: navigate }))

const actor = '01900000-0000-7000-8000-00000000000a'
const project = { id: 'project-a', name: '项目 A', billingProjectId: 'project-a', revision: 1, createdAt: '', updatedAt: '' }

const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })
const signedIn = () => json(200, {
  actor: { actorId: actor, roles: ['student'], expiresAt: '2099-01-01T00:00:00.000Z' },
  authorizationRevision: 1,
  expiresAt: '2099-01-01T00:00:00.000Z',
  scopes: [{ kind: 'global' }],
})
// The gateway revoked the browser session with its first `account_disabled` answer.
const revoked = () => json(401, { diagnosticCode: 'unauthenticated', status: 401, detail: 'Authentication required' })

const Page = defineComponent({ setup: () => () => h('p', { 'data-testid': 'page' }, 'page content') })
const routes: RouteRecordRaw[] = [
  { path: '/project-page', component: Page, meta: { title: '项目页面', requiresAuth: true, projectScoped: true } },
  { path: '/help-page', component: Page, meta: { title: '使用手册' } },
]

enableAutoUnmount(afterEach)

describe('AppShell for an account disabled while signed in', () => {
  afterEach(() => {
    vi.unstubAllGlobals()
    vi.unstubAllEnvs()
    sessionStorage.clear()
    navigate.mockReset()
    listProjects.mockReset()
  })

  async function mountSignedIn(sessionAnswers?: () => Response) {
    setActivePinia(createPinia())
    sessionStorage.clear()
    vi.resetModules()
    vi.stubEnv('VITE_API_AUTH_MODE', 'bff')
    vi.stubGlobal('fetch', sessionAnswers
      ? vi.fn().mockResolvedValueOnce(signedIn()).mockImplementation(async () => sessionAnswers())
      : vi.fn().mockResolvedValueOnce(signedIn()).mockResolvedValue(revoked()))
    listProjects.mockResolvedValue({ data: { items: [project], nextCursor: null }, error: undefined })
    // Module-level auth, session and refusal state start fresh for every test.
    const { default: AppShell } = await import('@/components/layout/AppShell.vue')
    const { useAuth } = await import('@/composables/useAuth')
    const refusal = await import('@/api/accountDisabled')
    const router = createRouter({ history: createMemoryHistory(), routes })
    await router.push('/project-page?projectId=project-a')
    await router.isReady()
    const auth = useAuth()
    await auth.loadUser()
    const wrapper = mount(AppShell, {
      global: { plugins: [router], stubs: { TopAppBar: true, NavigationDrawer: true, AnnouncementBanner: true, AppFooter: true, ConsentDialog: true } },
    })
    await flushPromises()
    expect(wrapper.find('[data-testid="page"]').exists()).toBe(true)
    return { wrapper, auth, refusal, router }
  }

  it('shows the refusal with its next step and manual link instead of asking to sign in again', async () => {
    const { wrapper, auth, refusal } = await mountSignedIn()

    // A request is refused with 401 account_disabled; later session reads only say the session ended.
    refusal.reportAccountDisabled('req-disabled')
    await auth.loadUser()
    await flushPromises()

    const notice = wrapper.get('[data-testid="account-disabled"]')
    expect(notice.text()).toContain('账号已停用')
    expect(notice.get('.diagnostic-message').text()).toBe('该账号已被平台管理员停用。')
    expect(notice.get('.diagnostic-next-step').text()).toBe('账号停用后不能登录或调用接口。如需恢复，请联系平台管理员。')
    expect(notice.get('.diagnostic-help').attributes('href')).toBe('/help/student#account_disabled')
    expect(notice.get('.diagnostic-request-id').text()).toBe('req-disabled')
    expect(wrapper.find('[data-testid="project-context-signed-out"]').exists()).toBe(false)
    // The page stays mounted so an open terminal or console keeps its own refusal.
    expect(wrapper.find('[data-testid="page"]').exists()).toBe(true)
    expect(navigate).not.toHaveBeenCalled()
  })

  it('keeps public pages readable and signs in again only when the user asks', async () => {
    const { wrapper, auth, refusal, router } = await mountSignedIn()
    refusal.reportAccountDisabled()
    await auth.loadUser()

    await router.push('/help-page')
    await flushPromises()
    expect(wrapper.find('[data-testid="account-disabled"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="page"]').exists()).toBe(true)

    await router.push('/project-page?projectId=project-a')
    await flushPromises()
    await wrapper.get('[data-testid="account-disabled-login"]').trigger('click')

    expect(navigate).toHaveBeenCalledOnce()
    expect(navigate.mock.calls[0][0]).toMatch(/^\/auth\/login\?return_to=/)
    expect(refusal.accountDisabled.value).toBeNull()
    expect(sessionStorage.getItem('labweaver_account_disabled')).toBeNull()
  })

  it('shows the refusal instead of the signed-out gate while the session is read again', async () => {
    // A session read that never answers: the project context stays in doubt.
    const { wrapper, refusal } = await mountSignedIn(() => new Promise<Response>(() => undefined))
    refusal.reportAccountDisabled('req-disabled')
    await flushPromises()

    const notice = wrapper.get('[data-testid="account-disabled"]')
    expect(notice.get('.diagnostic-message').text()).toBe('该账号已被平台管理员停用。')
    expect(notice.get('.diagnostic-request-id').text()).toBe('req-disabled')
    expect(wrapper.find('[data-testid="project-context-identity-unknown"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="project-context-signed-out"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="page"]').exists()).toBe(true)
    expect(navigate).not.toHaveBeenCalled()
  })

  it('shows the refusal when the session read itself answers account_disabled', async () => {
    const { wrapper, auth, refusal } = await mountSignedIn(() => json(401, {
      diagnosticCode: 'account_disabled',
      detail: 'This account is disabled; contact a platform administrator',
      status: 401,
      retryable: false,
      requestId: 'req-session',
    }))

    // No request of the page reported it: this raw session read bypasses the API transport.
    await auth.loadUser()
    await flushPromises()

    const notice = wrapper.get('[data-testid="account-disabled"]')
    expect(notice.get('.diagnostic-request-id').text()).toBe('req-session')
    expect(wrapper.find('[data-testid="project-context-signed-out"]').exists()).toBe(false)
    expect(navigate).not.toHaveBeenCalled()
    expect(refusal.accountDisabled.value?.code).toBe('account_disabled')
  })
})
