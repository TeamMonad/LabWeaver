import { describe, it, expect, vi, beforeEach } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { createMemoryHistory, createRouter } from 'vue-router'
import type * as Sdk from '@labweaver/client-sdk'
import { advanceSessionEpoch } from '@/api/session'
import TopAppBar from '@/components/layout/TopAppBar.vue'

const sdk = vi.hoisted(() => ({
  getMe: vi.fn(),
  getSite: vi.fn(),
  listNotifications: vi.fn(),
}))

vi.mock('@labweaver/client-sdk', async (importOriginal) => ({ ...(await importOriginal<typeof Sdk>()), ...sdk }))

const authState = vi.hoisted(() => ({
  user: { value: null as { expired: boolean; profile: Record<string, unknown> } | null },
  isLoading: { value: false },
  error: { value: null as Error | null },
  isAuthenticated: { value: false },
  identityUnknown: { value: false },
  login: vi.fn(),
  logout: vi.fn(),
  endBrowserSession: vi.fn(),
}))

const projectsState = vi.hoisted(() => ({
  projects: { kind: 'empty' as const },
  selectedProjectId: null as string | null,
  selectedProject: null,
}))

vi.mock('@/composables/useAuth', () => ({
  useAuth: () => authState,
}))

vi.mock('@/composables/useProjects', () => ({
  useProjects: () => projectsState,
}))

vi.mock('@/config', () => ({
  OIDC_ENABLED: true,
  API_BASE_URL: '/api/v1',
  APP_TITLE: 'LabWeaver',
}))

async function createWrapper() {
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [{ path: '/:pathMatch(.*)*', component: { template: '<div />' } }],
  })
  await router.push('/')
  await router.isReady()
  return mount(TopAppBar, {
    props: { drawerOpen: false },
    global: {
      plugins: [createPinia(), router],
      stubs: {
        RouterLink: {
          props: ['to'],
          template: '<a :href="typeof to === \'string\' ? to : to.path"><slot /></a>',
        },
      },
    },
  })
}

describe('TopAppBar', () => {
  beforeEach(() => {
    // A new epoch drops the profile the previous test read.
    advanceSessionEpoch()
    sdk.getMe.mockReset().mockResolvedValue({ data: { issuer: 'i', subject: 's', roles: [], organizations: [], consent: { accepted: true } }, error: undefined })
    sdk.getSite.mockResolvedValue({ data: { siteName: 'LabWeaver' }, error: undefined })
    sdk.listNotifications.mockResolvedValue({ data: { items: [], unreadCount: 0 }, error: undefined })
    authState.user.value = null
    authState.isLoading.value = false
    authState.error.value = null
    authState.isAuthenticated.value = false
    authState.identityUnknown.value = false
    authState.logout.mockReset()
    authState.endBrowserSession.mockReset()
    projectsState.selectedProjectId = null
  })

  it('shows unauthenticated state and login button', async () => {
    const wrapper = await createWrapper()
    expect(wrapper.text()).toContain('未认证')
    expect(wrapper.text()).toContain('登录')
  })

  it('keeps the logout entry while the identity is unknown and ends the session through the actor-bound path', async () => {
    authState.identityUnknown.value = true
    const wrapper = await createWrapper()

    expect(wrapper.text()).toContain('账号未确认')
    const logout = wrapper.get('[data-testid="identity-unknown-logout"]')
    expect(logout.attributes('aria-label')).toBe('退出')
    await logout.trigger('click')
    expect(authState.endBrowserSession).toHaveBeenCalledOnce()
    expect(authState.logout).not.toHaveBeenCalled()
  })

  it('names the signed-in browser session from /api/v1/me', async () => {
    sdk.getMe.mockResolvedValue({ data: { issuer: 'i', subject: 'kc-1', username: '2024001', displayName: '张老师', roles: [], organizations: [], consent: { accepted: true } }, error: undefined })
    authState.isAuthenticated.value = true
    const wrapper = await createWrapper()
    await flushPromises()

    expect(sdk.getMe).toHaveBeenCalledOnce()
    expect(wrapper.get('.user-name').text()).toBe('张老师')
    expect(wrapper.text()).not.toContain('已登录用户')
  })

  it('falls back to the username, and never shows the subject', async () => {
    sdk.getMe.mockResolvedValue({ data: { issuer: 'i', subject: 'kc-1234567890', username: '2024001', displayName: null, roles: [], organizations: [], consent: { accepted: true } }, error: undefined })
    authState.isAuthenticated.value = true
    const wrapper = await createWrapper()
    await flushPromises()

    expect(wrapper.get('.user-name').text()).toBe('2024001')
    expect(wrapper.text()).not.toContain('kc-1234567890')
  })

  it('shows a neutral name while the profile cannot be read', async () => {
    sdk.getMe.mockResolvedValue({ data: undefined, error: { status: 503, retryable: true, diagnosticCode: 'cluster_unavailable', detail: 'down' } })
    authState.isAuthenticated.value = true
    const wrapper = await createWrapper()
    await flushPromises()

    expect(wrapper.get('.user-name').text()).toBe('已登录用户')
  })

  it('shows authentication errors instead of hiding a failed logout', async () => {
    authState.user.value = { expired: false, profile: { roles: [] } }
    authState.isAuthenticated.value = true
    authState.error.value = new Error('BFF logout failed with HTTP 503')
    const wrapper = await createWrapper()

    expect(wrapper.get('[role="alert"]').text()).toContain('BFF logout failed with HTTP 503')
  })

  it('emits toggleDrawer when menu button is clicked', async () => {
    const wrapper = await createWrapper()
    await wrapper.find('button[aria-label="打开导航"]').trigger('click')
    expect(wrapper.emitted('toggleDrawer')).toHaveLength(1)
  })
})
