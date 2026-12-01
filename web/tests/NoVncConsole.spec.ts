import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount } from '@vue/test-utils'
import { nextTick } from 'vue'
import NoVncConsole from '@/components/console/NoVncConsole.vue'
import type { ConsoleTarget } from '@/composables/useConsoleSession'
import { accountDisabled, clearAccountDisabled } from '@/api/accountDisabled'
import { FakeWebSocket } from './fakeWebSocket'

const rfbState = vi.hoisted(() => {
  class FakeRfb {
    listeners = new Map<string, (event: CustomEvent) => void>()
    disconnect = vi.fn()

    constructor(
      public readonly target: Element,
      public readonly channel: FakeWebSocket,
      public readonly options?: Record<string, unknown>,
    ) {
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

vi.mock('@novnc/novnc/lib/rfb', () => ({ default: rfbState.FakeRfb }))

function target(): ConsoleTarget {
  return { connectUrl: '/connect/console/opaque-locator', subprotocol: 'labweaver.console.novnc.v1' }
}

describe('NoVncConsole', () => {
  beforeEach(() => {
    rfbState.instances.length = 0
    FakeWebSocket.instances.length = 0
    vi.stubGlobal('WebSocket', FakeWebSocket)
    vi.useFakeTimers()
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.unstubAllGlobals()
    clearAccountDisabled()
  })

  it('uses only the one-time locator and protocol, then requires manual reissuance after disconnect', async () => {
    const wrapper = mount(NoVncConsole, { props: { target: target() } })
    expect(rfbState.instances).toHaveLength(1)
    const instance = rfbState.instances[0]
    // The page opens the socket itself (to read the Gateway's close code) and hands it to noVNC.
    expect(instance.channel).toBe(FakeWebSocket.instances[0])
    expect(instance.channel.url).toBe('ws://localhost:3000/connect/console/opaque-locator')
    expect(instance.channel.protocols).toBe('labweaver.console.novnc.v1')
    expect(instance.options).toBeUndefined()
    expect(wrapper.get('[data-testid="novnc-connection-state"]').text()).toBe('图形控制台正在连接')

    instance.dispatch('connect', {})
    await nextTick()
    expect(wrapper.get('[data-testid="novnc-connection-state"]').text()).toBe('图形控制台已连接')

    instance.dispatch('disconnect', { clean: false })
    await nextTick()
    expect(wrapper.get('[data-testid="novnc-connection-state"]').text()).toBe('图形控制台已断开')
    vi.advanceTimersByTime(30_000)
    expect(rfbState.instances).toHaveLength(1)
    expect(wrapper.emitted('stateChange')).toContainEqual([
      'closed',
      'CONSOLE_UPSTREAM_UNAVAILABLE',
    ])
    wrapper.unmount()
    expect(instance.disconnect).toHaveBeenCalledOnce()
  })

  it('surfaces security denial without requesting a VNC credential or retrying', async () => {
    const wrapper = mount(NoVncConsole, { props: { target: target() } })
    const instance = rfbState.instances[0]
    instance.dispatch('securityfailure', { reason: 1 })
    await nextTick()
    vi.advanceTimersByTime(30_000)

    expect(rfbState.instances).toHaveLength(1)
    expect(instance.options).toBeUndefined()
    expect(wrapper.get('[data-testid="novnc-connection-state"]').text()).toBe('图形控制台连接失败')
    expect(wrapper.emitted('stateChange')).toContainEqual(['error', 'CONSOLE_DENIED'])
    expect(wrapper.emitted('stateChange')?.filter(([state]) => state === 'error')).toHaveLength(1)
  })

  it.each([
    [4401, 'account_disabled', 'account_disabled'],
    [4401, 'unauthenticated', 'CONSOLE_EXPIRED'],
    [4403, 'forbidden', 'CONSOLE_DENIED'],
    [4404, 'gone', 'CONSOLE_GONE'],
  ])('reports the Gateway close %i %s as %s', async (code, reason, expected) => {
    const wrapper = mount(NoVncConsole, { props: { target: target() } })
    const instance = rfbState.instances[0]
    instance.dispatch('connect', {})

    // noVNC reports a server-side close as a clean disconnect without its code.
    instance.channel.serverClose(code, reason)
    instance.dispatch('disconnect', { clean: true })
    await nextTick()

    expect(wrapper.emitted('stateChange')).toContainEqual(['closed', expected])
    expect(accountDisabled.value?.code).toBe(expected === 'account_disabled' ? 'account_disabled' : undefined)
  })
})
