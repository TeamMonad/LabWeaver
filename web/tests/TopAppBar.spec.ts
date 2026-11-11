import { describe, it, expect, vi, beforeEach } from 'vitest'
import { mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { createMemoryHistory, createRouter } from 'vue-router'
import TopAppBar from '@/components/layout/TopAppBar.vue'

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

  it('names the signed-in user from the session profile', async () => {
    authState.user.value = { expired: false, profile: { roles: [], name: '张老师' } }
    authState.isAuthenticated.value = true
    const wrapper = await createWrapper()

    expect(wrapper.text()).toContain('张老师')
  })

  it('does not show an internal actor id as the display name', async () => {
    authState.user.value = { expired: false, profile: { roles: [], actor_id: 'actor-1234567890' } }
    authState.isAuthenticated.value = true
    const wrapper = await createWrapper()

    expect(wrapper.text()).toContain('已登录用户')
    expect(wrapper.text()).not.toContain('actor-1234567890')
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
