import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createRouter, createMemoryHistory } from 'vue-router'
import NavigationDrawer from '@/components/layout/NavigationDrawer.vue'

const authState = vi.hoisted(() => ({
  user: { value: { expired: false, profile: { roles: ['platform_admin'] } } },
  isAuthenticated: { value: true },
}))

// The compact drawer embeds GcpProjectSelector, which reads the project list state.
const projectsState = vi.hoisted(() => ({
  selectedProjectId: 'project-1',
  selectedProject: null,
  projects: { kind: 'idle' },
  settledProjects: { kind: 'idle' },
  load: () => Promise.resolve(),
  select: () => undefined,
}))

vi.mock('@/composables/useAuth', () => ({
  useAuth: () => authState,
}))

vi.mock('@/composables/useProjects', () => ({
  useProjects: () => projectsState,
}))

const runtimeState = vi.hoisted(() => ({ value: { kind: 'ready', features: 'sandbox' } as Record<string, unknown> }))
vi.mock('@/config/runtime', () => ({ runtimeConfig: runtimeState }))

async function createWrapper() {
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [{ path: '/:pathMatch(.*)*', component: { template: '<div />' } }],
  })
  await router.push('/')
  await router.isReady()
  const wrapper = mount(NavigationDrawer, {
    props: { open: true },
    global: { plugins: [router] },
  })
  return { wrapper, router }
}

describe('NavigationDrawer', () => {
  beforeEach(() => {
    authState.user.value = { expired: false, profile: { roles: ['platform_admin'] } }
    authState.isAuthenticated.value = true
    projectsState.selectedProjectId = 'project-1'
    runtimeState.value = { kind: 'ready', features: 'sandbox' }
  })

  it('shows Sandbox, Resources and Supervisor to a platform administrator on a sandbox deployment', async () => {
    const { wrapper } = await createWrapper()

    expect(wrapper.findAll('[data-nav-group]').map((group) => group.attributes('data-nav-group'))).toEqual(['sandbox', 'resources', 'supervisor', 'account'])
    expect(wrapper.text()).toContain('Sandbox 会话')
    expect(wrapper.text()).toContain('应用接入')
    expect(wrapper.text()).not.toContain('Workspace')
    for (const retired of ['教学管理', '我的实验', '项目与工作', '平台管理']) expect(wrapper.text()).not.toContain(retired)
  })

  it('hides Supervisor from accounts without platform_admin', async () => {
    authState.user.value = { expired: false, profile: { roles: [] } }
    const { wrapper } = await createWrapper()

    expect(wrapper.findAll('[data-nav-group]').map((group) => group.attributes('data-nav-group'))).toEqual(['sandbox', 'resources', 'account'])
    expect(wrapper.text()).not.toContain('应用接入')
  })

  it('links the project-scoped Sandbox page with the selected project', async () => {
    const { wrapper } = await createWrapper()
    const link = wrapper.findAll('.drawer-item').find((item) => item.text().includes('Sandbox 会话'))
    expect(link?.attributes('href')).toBe('/sandboxes?projectId=project-1')
  })

  it('explains an unreadable deployment config instead of guessing scenarios', async () => {
    runtimeState.value = { kind: 'unavailable', reason: 'HTTP 404' }
    const { wrapper } = await createWrapper()

    expect(wrapper.findAll('[data-nav-group]')).toHaveLength(0)
    expect(wrapper.text()).toContain('无法读取本部署的功能配置')
  })

  it('does not retain links from an expired session', async () => {
    authState.user.value = { expired: true, profile: { roles: ['platform_admin'] } }
    authState.isAuthenticated.value = false
    const { wrapper } = await createWrapper()

    expect(wrapper.findAll('[data-nav-group]')).toHaveLength(0)
    expect(wrapper.findAll('.drawer-item')).toHaveLength(0)
    expect(wrapper.text()).toContain('登录后显示可用功能')
  })

  describe('modal (compact viewport)', () => {
    const originalWidth = window.innerWidth
    beforeEach(() => { Object.defineProperty(window, 'innerWidth', { configurable: true, value: 390 }) })
    afterEach(() => { Object.defineProperty(window, 'innerWidth', { configurable: true, value: originalWidth }) })

    async function mountModal(open: boolean) {
      const router = createRouter({ history: createMemoryHistory(), routes: [{ path: '/:pathMatch(.*)*', component: { template: '<div />' } }] })
      await router.push('/')
      await router.isReady()
      const wrapper = mount(NavigationDrawer, { props: { open }, global: { plugins: [router] }, attachTo: document.body })
      await flushPromises()
      return wrapper
    }

    it('renders a modal dialog with focus on the close button and closes on Escape', async () => {
      const wrapper = await mountModal(true)
      const dialog = document.body.querySelector('[role="dialog"]')
      expect(dialog?.classList.contains('navigation-drawer--modal')).toBe(true)
      expect(dialog?.textContent).toContain('应用导航')
      expect(document.activeElement?.getAttribute('aria-label')).toBe('关闭导航')
      expect(wrapper.find('.rail-toggle').exists()).toBe(false)
      document.activeElement?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
      await flushPromises()
      expect(wrapper.emitted('close')).toHaveLength(1)
      wrapper.unmount()
    })

    it('renders nothing while closed', async () => {
      const wrapper = await mountModal(false)
      expect(document.body.querySelector('.navigation-drawer')).toBeNull()
      wrapper.unmount()
    })

    it('offers the project selector inside the compact drawer', async () => {
      const wrapper = await mountModal(true)
      const dialog = document.body.querySelector('[role="dialog"]')
      expect(dialog?.querySelector('.drawer-project .gcp-project-selector')).not.toBeNull()
      wrapper.unmount()
    })
  })

  it('keeps the project selector in the top bar when the drawer is docked', async () => {
    const { wrapper } = await createWrapper()
    expect(wrapper.find('.drawer-project').exists()).toBe(false)
  })
})
