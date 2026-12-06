import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import type * as Navigation from '@/utils/navigation'
// Loading the shell's graph once here moves the cold transform into file
// collection; each test re-imports it after vi.resetModules().
import '@/components/layout/AppShell.vue'

const listProjects = vi.hoisted(() => vi.fn())
const navigate = vi.hoisted(() => vi.fn())

vi.mock('@labweaver/client-sdk', () => ({ listPlatformProjects: listProjects, getPlatformProject: vi.fn() }))
// The real router gates every scenario route on the deployed features.
vi.mock('@/config/runtime', () => ({ runtimeConfig: { value: { kind: 'ready', features: 'sandbox' } } }))
vi.mock('@/utils/navigation', async (importOriginal) => ({ ...(await importOriginal<typeof Navigation>()), navigateTopLevel: navigate }))

const project = { id: 'project-a', name: '项目 A', billingProjectId: 'project-a', revision: 1, createdAt: '', updatedAt: '' }

const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })
/** The session read that reports the account as disabled, on a tab that holds no refusal yet. */
const disabledSession = () => json(401, {
  diagnosticCode: 'account_disabled',
  detail: 'This account is disabled; contact a platform administrator',
  status: 401,
  retryable: false,
  requestId: 'req-reload',
})

enableAutoUnmount(afterEach)

describe('a protected page reloaded while the account is disabled', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    sessionStorage.clear()
    navigate.mockReset()
    listProjects.mockReset()
  })

  afterEach(() => {
    vi.unstubAllGlobals()
    vi.unstubAllEnvs()
    sessionStorage.clear()
  })

  /** The real router guard and the real session read; only the SDK and navigation are faked. */
  async function reloadProtectedPage() {
    vi.resetModules()
    vi.stubEnv('VITE_API_AUTH_MODE', 'bff')
    // The guard's own session read is the first request of a reload: it is the
    // answer that reports the disable on a tab that holds no refusal yet.
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(disabledSession()))
    listProjects.mockResolvedValue({ data: { items: [project], nextCursor: null }, error: undefined })
    const { default: router } = await import('@/router')
    const refusal = await import('@/api/accountDisabled')
    await router.push('/account/profile')
    const { default: AppShell } = await import('@/components/layout/AppShell.vue')
    const wrapper = mount(AppShell, {
      global: {
        plugins: [router],
        // The guard and the shell are real; the routed page is not what this spec checks.
        stubs: { TopAppBar: true, NavigationDrawer: true, AnnouncementBanner: true, AppFooter: true, ConsentDialog: true, RouterView: true },
      },
    })
    await flushPromises()
    return { wrapper, router, refusal }
  }

  it('stays on the page, shows the refusal and never starts a sign-in', async () => {
    const { wrapper, router, refusal } = await reloadProtectedPage()

    expect(router.currentRoute.value.path).toBe('/account/profile')
    expect(navigate).not.toHaveBeenCalled()
    expect(refusal.accountDisabled.value?.code).toBe('account_disabled')
    expect(refusal.accountDisabled.value?.requestId).toBe('req-reload')
    expect(sessionStorage.getItem('labweaver_account_disabled')).toContain('req-reload')

    const notice = wrapper.get('[data-testid="account-disabled"]')
    expect(notice.text()).toContain('账号已停用')
    expect(notice.get('.diagnostic-help').attributes('href')).toBe('/help/student#account_disabled')
    // The routed view stays rendered instead of being replaced by the refusal.
    expect(wrapper.findComponent({ name: 'RouterView' }).exists()).toBe(true)
    expect(wrapper.find('[data-testid="project-context-signed-out"]').exists()).toBe(false)
  })

  it('signs in again only when the user asks, which clears the refusal', async () => {
    const { wrapper, refusal } = await reloadProtectedPage()

    await wrapper.get('[data-testid="account-disabled-login"]').trigger('click')
    await flushPromises()

    expect(navigate).toHaveBeenCalledOnce()
    expect(navigate.mock.calls[0][0]).toMatch(/^\/auth\/login\?return_to=/)
    expect(refusal.accountDisabled.value).toBeNull()
    expect(sessionStorage.getItem('labweaver_account_disabled')).toBeNull()
  })
})
