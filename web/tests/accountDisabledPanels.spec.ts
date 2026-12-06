import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { h } from 'vue'
import { createMemoryHistory, createRouter, type RouteRecordRaw } from 'vue-router'
import type * as Sdk from '@labweaver/client-sdk'
import type * as Navigation from '@/utils/navigation'
import { FakeWebSocket } from './fakeWebSocket'

const sdk = vi.hoisted(() => ({
  createSandboxTerminal: vi.fn(),
  connectTerminal: vi.fn(),
  getResourceTerminal: vi.fn(),
  createResourceConsole: vi.fn(),
  connectConsole: vi.fn(),
  listPlatformProjects: vi.fn(),
  getPlatformProject: vi.fn(),
}))
const navigate = vi.hoisted(() => vi.fn())
const rfb = vi.hoisted(() => {
  class FakeRfb {
    static instances: FakeRfb[] = []
    listeners = new Map<string, (event: CustomEvent) => void>()
    disconnect = vi.fn()
    constructor(_target: Element, readonly channel: FakeWebSocket) {
      FakeRfb.instances.push(this)
    }
    addEventListener(name: string, listener: (event: CustomEvent) => void) {
      this.listeners.set(name, listener)
    }
    dispatch(name: string, detail: object = {}) {
      this.listeners.get(name)?.(new CustomEvent(name, { detail }))
    }
  }
  return { FakeRfb }
})

vi.mock('@labweaver/client-sdk', async (importOriginal) => ({ ...(await importOriginal<typeof Sdk>()), ...sdk }))
vi.mock('@/utils/navigation', async (importOriginal) => ({ ...(await importOriginal<typeof Navigation>()), navigateTopLevel: navigate }))
vi.mock('@novnc/novnc/lib/rfb', () => ({ default: rfb.FakeRfb }))

const ok = <T>(data: T) => ({ data, error: undefined })
const SANDBOX = '0198f3a4-0000-7000-8000-0000000000c1'
const RESOURCE = '0198f3a4-0000-7000-8000-0000000000d1'
const actor = '01900000-0000-7000-8000-00000000000a'
const project = { id: 'project-a', name: '项目 A', billingProjectId: 'project-a', revision: 1, createdAt: '', updatedAt: '' }

enableAutoUnmount(afterEach)

/**
 * The shell, the panels and the refusal state must come from one module graph, and
 * the auth mode is read when that graph loads. So the graph is imported here, after
 * `vi.stubEnv` and `vi.resetModules`, instead of at the top of the file.
 */
async function mountShell(path: '/terminal' | '/console') {
  vi.resetModules()
  vi.stubEnv('VITE_API_AUTH_MODE', 'bff')
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue(new Response(JSON.stringify({
    actor: { actorId: actor, roles: ['student'], expiresAt: '2099-01-01T00:00:00.000Z' },
    authorizationRevision: 1,
    expiresAt: '2099-01-01T00:00:00.000Z',
    scopes: [{ kind: 'global' }],
  }), { status: 200, headers: { 'content-type': 'application/json' } })))
  sdk.listPlatformProjects.mockResolvedValue(ok({ items: [project], nextCursor: null }))

  const { default: AppShell } = await import('@/components/layout/AppShell.vue')
  const { default: SandboxTerminalPanel } = await import('@/components/sandbox/SandboxTerminalPanel.vue')
  const { default: VmConsolePanel } = await import('@/components/resources/VmConsolePanel.vue')
  const { useAuth } = await import('@/composables/useAuth')
  const refusal = await import('@/api/accountDisabled')

  // Plain render functions, not components: a test file has no need for two components.
  const terminalPage = () => h(SandboxTerminalPanel, { sandboxId: SANDBOX, actorId: actor, canOpen: true })
  terminalPage.displayName = 'TerminalPage'
  const consolePage = () => h(VmConsolePanel, { resourceId: RESOURCE, kind: 'vnc', canOpen: true, disabledReason: '' })
  consolePage.displayName = 'ConsolePage'
  const routes: RouteRecordRaw[] = [
    { path: '/terminal', component: terminalPage, meta: { title: '终端', requiresAuth: true, projectScoped: true } },
    { path: '/console', component: consolePage, meta: { title: '控制台', requiresAuth: true, projectScoped: true } },
  ]
  const router = createRouter({ history: createMemoryHistory(), routes })
  await router.push(path)
  await router.isReady()
  // The page is open and signed in; only then is the account disabled.
  await useAuth().loadUser()
  const wrapper = mount(AppShell, {
    global: {
      plugins: [router],
      stubs: { TopAppBar: true, NavigationDrawer: true, AnnouncementBanner: true, AppFooter: true, ConsentDialog: true, XtermConsole: true },
    },
  })
  await flushPromises()
  return { wrapper, refusal }
}

beforeEach(() => {
  setActivePinia(createPinia())
  FakeWebSocket.instances.length = 0
  rfb.FakeRfb.instances.length = 0
  vi.stubGlobal('WebSocket', FakeWebSocket)
  sessionStorage.clear()
  navigate.mockReset()
  for (const mock of Object.values(sdk)) mock.mockReset()
})

afterEach(() => {
  vi.unstubAllGlobals()
  vi.unstubAllEnvs()
  sessionStorage.clear()
})

describe('an open terminal when the account is disabled', () => {
  it('stays on the page and shows its own refusal with the manual link', async () => {
    sdk.getResourceTerminal.mockResolvedValue({ data: undefined, error: { status: 404 } })
    sdk.createSandboxTerminal.mockResolvedValue(ok({ terminalId: 't-1', session: 'lw-1' }))
    sdk.connectTerminal.mockResolvedValue(ok({ connectUrl: '/connect/terminals/t-1' }))
    const { wrapper, refusal } = await mountShell('/terminal')

    await wrapper.get('[data-testid="terminal-open"]').trigger('click')
    await flushPromises()
    expect(FakeWebSocket.instances).toHaveLength(1)

    // The Gateway closes the stream because the account was disabled.
    FakeWebSocket.instances[0].serverClose(4401, 'account_disabled')
    refusal.reportAccountDisabled('req-d')
    await flushPromises()

    // The shell no longer replaces the page, so the panel is still there.
    expect(wrapper.find('.terminal-panel').exists()).toBe(true)
    expect(wrapper.get('[data-testid="terminal-status"]').text()).toBe('账号已停用')
    const banner = wrapper.get('[data-testid="terminal-account-disabled"]')
    expect(banner.get('.diagnostic-help').attributes('href')).toBe('/help/student#account_disabled')
    expect(wrapper.find('[data-testid="terminal-reconnect"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="terminal-expired"]').exists()).toBe(false)
    // And the shell's own refusal is shown alongside it, not instead of it.
    expect(wrapper.get('[data-testid="account-disabled"]').exists()).toBe(true)
    expect(navigate).not.toHaveBeenCalled()
  })
})

describe('an open VNC console when the account is disabled', () => {
  it('stays on the page and shows its own refusal without offering to reconnect', async () => {
    sdk.createResourceConsole.mockResolvedValue(ok({ consoleId: 'c-1' }))
    sdk.connectConsole.mockResolvedValue(ok({ connectUrl: '/connect/consoles/c-1' }))
    const { wrapper, refusal } = await mountShell('/console')

    await wrapper.get('[data-testid="console-open-vnc"]').trigger('click')
    await flushPromises()
    const instance = rfb.FakeRfb.instances[0]
    instance.dispatch('connect')

    instance.channel.serverClose(4401, 'account_disabled')
    refusal.reportAccountDisabled('req-d')
    await flushPromises()

    expect(wrapper.find('.vm-console-panel').exists()).toBe(true)
    expect(wrapper.get('[data-testid="console-status-vnc"]').text()).toBe('账号已停用')
    const banner = wrapper.get('[data-testid="console-account-disabled-vnc"]')
    expect(banner.get('.diagnostic-help').attributes('href')).toBe('/help/student#account_disabled')
    expect(wrapper.find('[data-testid="console-reconnect-vnc"]').exists()).toBe(false)
    expect(wrapper.get('[data-testid="account-disabled"]').exists()).toBe(true)
    expect(navigate).not.toHaveBeenCalled()
  })
})
