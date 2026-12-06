import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import SandboxTerminalPanel from '@/components/sandbox/SandboxTerminalPanel.vue'
import VmConsolePanel from '@/components/resources/VmConsolePanel.vue'
import { accountDisabled, clearAccountDisabled, reportAccountDisabled } from '@/api/accountDisabled'
import { FakeWebSocket } from './fakeWebSocket'

const sdk = vi.hoisted(() => ({
  createSandboxTerminal: vi.fn(),
  connectTerminal: vi.fn(),
  getResourceTerminal: vi.fn(),
  createResourceConsole: vi.fn(),
  connectConsole: vi.fn(),
}))
const login = vi.hoisted(() => vi.fn())

const rfb = vi.hoisted(() => {
  class FakeRfb {
    listeners = new Map<string, (event: CustomEvent) => void>()
    disconnect = vi.fn()
    constructor(_target: Element, readonly channel: FakeWebSocket) {
      state.instances.push(this)
    }
    addEventListener(name: string, listener: (event: CustomEvent) => void) {
      this.listeners.set(name, listener)
    }
    dispatch(name: string, detail: object) {
      this.listeners.get(name)?.(new CustomEvent(name, { detail }))
    }
  }
  const state = { instances: [] as FakeRfb[], FakeRfb }
  return state
})

vi.mock('@labweaver/client-sdk', async (importOriginal) => ({ ...(await importOriginal<typeof Sdk>()), ...sdk }))
vi.mock('@/composables/useAuth', () => ({ useAuth: () => ({ login }) }))
vi.mock('@novnc/novnc/lib/rfb', () => ({ default: rfb.FakeRfb }))

const ok = <T>(data: T) => ({ data, error: undefined })
const SANDBOX = '0198f3a4-0000-7000-8000-0000000000c1'
const RESOURCE = '0198f3a4-0000-7000-8000-0000000000d1'

const mounted: Array<{ unmount: () => void }> = []

function mountPanel<P>(component: unknown, props: P, stubs: Record<string, boolean> = {}) {
  const wrapper = mount(component as never, { props: props as never, global: { stubs } })
  mounted.push(wrapper)
  return wrapper
}

beforeEach(() => {
  FakeWebSocket.instances.length = 0
  rfb.instances.length = 0
  vi.stubGlobal('WebSocket', FakeWebSocket)
  sessionStorage.clear()
})

afterEach(() => {
  // Every panel goes before the next test: a mounted XtermConsole keeps its
  // real terminal and rejects in a later flush, which fails unrelated tests.
  while (mounted.length) mounted.pop()?.unmount()
  vi.unstubAllGlobals()
  for (const mock of Object.values(sdk)) mock.mockReset()
  login.mockReset()
  clearAccountDisabled()
  document.body.innerHTML = ''
})

async function openTerminal() {
  sdk.createSandboxTerminal.mockResolvedValue(ok({ terminalId: 't-1', session: 'lw-1' }))
  sdk.connectTerminal.mockResolvedValue(ok({ connectUrl: '/connect/terminals/t-1' }))
  const wrapper = mountPanel(SandboxTerminalPanel, { sandboxId: SANDBOX, actorId: 'actor-1', canOpen: true }, { XtermConsole: true })
  await flushPromises()
  await wrapper.get('[data-testid="terminal-open"]').trigger('click')
  await flushPromises()
  expect(FakeWebSocket.instances).toHaveLength(1)
  return wrapper
}

describe('a stream closed because the account was disabled', () => {
  it('shows the terminal refusal instead of a reconnect or sign-in prompt', async () => {
    const wrapper = await openTerminal()

    FakeWebSocket.instances[0].serverClose(4401, 'account_disabled')
    await flushPromises()

    expect(wrapper.get('[data-testid="terminal-status"]').text()).toBe('账号已停用')
    const banner = wrapper.get('[data-testid="terminal-account-disabled"]')
    expect(banner.get('.diagnostic-message').text()).toBe('该账号已被平台管理员停用。')
    expect(banner.get('.diagnostic-next-step').text()).toBe('账号停用后不能登录或调用接口。如需恢复，请联系平台管理员。')
    expect(banner.get('.diagnostic-help').attributes('href')).toBe('/help/student#account_disabled')
    expect(wrapper.find('[data-testid="terminal-reconnect"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="terminal-expired"]').exists()).toBe(false)
    // The shell shows the same refusal in place of every protected page.
    expect(accountDisabled.value?.code).toBe('account_disabled')
  })

  it('keeps the sign-in prompt for a terminal closed because the login expired', async () => {
    const wrapper = await openTerminal()

    FakeWebSocket.instances[0].serverClose(4401, 'unauthenticated')
    await flushPromises()

    expect(wrapper.get('[data-testid="terminal-status"]').text()).toBe('登录已过期')
    expect(wrapper.find('[data-testid="terminal-expired"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="terminal-account-disabled"]').exists()).toBe(false)
    expect(accountDisabled.value).toBeNull()
  })

  it('shows the VNC console refusal without offering to reconnect', async () => {
    sdk.createResourceConsole.mockResolvedValue(ok({ consoleId: 'c-1' }))
    sdk.connectConsole.mockResolvedValue(ok({ connectUrl: '/connect/consoles/c-1' }))
    const wrapper = mountPanel(VmConsolePanel, { resourceId: RESOURCE, kind: 'vnc', canOpen: true, disabledReason: '' })
    await wrapper.get('[data-testid="console-open-vnc"]').trigger('click')
    await flushPromises()
    const instance = rfb.instances[0]
    instance.dispatch('connect', {})

    instance.channel.serverClose(4401, 'account_disabled')
    instance.dispatch('disconnect', { clean: true })
    await flushPromises()

    expect(wrapper.get('[data-testid="console-status-vnc"]').text()).toBe('账号已停用')
    expect(wrapper.get('.diagnostic-message').text()).toBe('该账号已被平台管理员停用。')
    expect(wrapper.get('.diagnostic-help').attributes('href')).toBe('/help/student#account_disabled')
    expect(wrapper.find('[data-testid="console-reconnect-vnc"]').exists()).toBe(false)
    expect(wrapper.find('.diagnostic-retry').exists()).toBe(false)
  })
})

// Round 3: the gateway closed the streams with the plain `unauthenticated`
// reason and 1011 because it had already revoked the session. Signing in again
// cannot help while the shell holds the refusal this tab was answered with, so
// the refusal is reported after the stream was opened and answered `unauthenticated`.
describe('a stream closed while the shell holds an account_disabled refusal', () => {
  it('shows the terminal refusal without a reconnect or sign-in prompt', async () => {
    const wrapper = await openTerminal()
    reportAccountDisabled('req-disabled')

    FakeWebSocket.instances[0].serverClose(4401, 'unauthenticated')
    await flushPromises()

    expect(wrapper.get('[data-testid="terminal-status"]').text()).toBe('账号已停用')
    const banner = wrapper.get('[data-testid="terminal-account-disabled"]')
    expect(banner.get('.diagnostic-message').text()).toBe('该账号已被平台管理员停用。')
    expect(banner.get('.diagnostic-next-step').text()).toBe('账号停用后不能登录或调用接口。如需恢复，请联系平台管理员。')
    expect(banner.get('.diagnostic-help').attributes('href')).toBe('/help/student#account_disabled')
    expect(banner.get('.diagnostic-request-id').text()).toBe('req-disabled')
    expect(wrapper.find('[data-testid="terminal-reconnect"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="terminal-expired"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="terminal-disconnect"]').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('重新登录')
    expect(login).not.toHaveBeenCalled()
  })

  it('shows the terminal refusal for an upstream close while the account is disabled', async () => {
    const wrapper = await openTerminal()
    reportAccountDisabled()

    FakeWebSocket.instances[0].serverClose(1011, 'upstream_unavailable')
    await flushPromises()

    expect(wrapper.get('[data-testid="terminal-status"]').text()).toBe('账号已停用')
    expect(wrapper.get('[data-testid="terminal-account-disabled"]').get('.diagnostic-help').attributes('href')).toBe('/help/student#account_disabled')
    expect(wrapper.find('[data-testid="terminal-reconnect"]').exists()).toBe(false)
  })

  it('does not open a new terminal while the refusal is held', async () => {
    reportAccountDisabled()
    sdk.getResourceTerminal.mockResolvedValue({ error: { diagnosticCode: 'unauthenticated', status: 401 } })
    const wrapper = mountPanel(SandboxTerminalPanel, { sandboxId: SANDBOX, actorId: 'actor-1', canOpen: true }, { XtermConsole: true })
    await flushPromises()

    const open = wrapper.get('[data-testid="terminal-open"]')
    expect((open.element as HTMLButtonElement).disabled).toBe(true)
    expect(wrapper.get('[data-testid="terminal-account-disabled"]').get('.diagnostic-help').attributes('href')).toBe('/help/student#account_disabled')
    await open.trigger('click')
    await flushPromises()
    expect(sdk.createSandboxTerminal).not.toHaveBeenCalled()
  })

  it('shows the VNC console refusal without offering to reconnect', async () => {
    sdk.createResourceConsole.mockResolvedValue(ok({ consoleId: 'c-1' }))
    sdk.connectConsole.mockResolvedValue(ok({ connectUrl: '/connect/consoles/c-1' }))
    const wrapper = mountPanel(VmConsolePanel, { resourceId: RESOURCE, kind: 'vnc', canOpen: true, disabledReason: '' })
    await wrapper.get('[data-testid="console-open-vnc"]').trigger('click')
    await flushPromises()
    const instance = rfb.instances[0]
    instance.dispatch('connect', {})
    reportAccountDisabled()

    instance.channel.serverClose(1011, 'upstream_unavailable')
    instance.dispatch('disconnect', { clean: true })
    await flushPromises()

    expect(wrapper.get('[data-testid="console-status-vnc"]').text()).toBe('账号已停用')
    const banner = wrapper.get('[data-testid="console-account-disabled-vnc"]')
    expect(banner.get('.diagnostic-message').text()).toBe('该账号已被平台管理员停用。')
    expect(banner.get('.diagnostic-help').attributes('href')).toBe('/help/student#account_disabled')
    expect(wrapper.find('[data-testid="console-reconnect-vnc"]').exists()).toBe(false)
    expect(wrapper.find('.diagnostic-retry').exists()).toBe(false)
  })

  it('shows the serial console refusal without offering to reconnect', async () => {
    sdk.createResourceConsole.mockResolvedValue(ok({ consoleId: 'c-2' }))
    sdk.connectConsole.mockResolvedValue(ok({ connectUrl: '/connect/consoles/c-2' }))
    const wrapper = mountPanel(VmConsolePanel, { resourceId: RESOURCE, kind: 'serial', canOpen: true, disabledReason: '' }, { XtermConsole: true })
    await wrapper.get('[data-testid="console-open-serial"]').trigger('click')
    await flushPromises()
    reportAccountDisabled()

    FakeWebSocket.instances[0].serverClose(4401, 'unauthenticated')
    await flushPromises()

    expect(wrapper.get('[data-testid="console-status-serial"]').text()).toBe('账号已停用')
    expect(wrapper.get('[data-testid="console-account-disabled-serial"]').get('.diagnostic-help').attributes('href')).toBe('/help/student#account_disabled')
    expect(wrapper.find('[data-testid="console-reconnect-serial"]').exists()).toBe(false)
    expect(wrapper.find('.diagnostic-retry').exists()).toBe(false)
  })
})
