import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import NoVncConsole from '@/components/console/NoVncConsole.vue'
import { ABNORMAL_CLOSE_CODE, gatewayCloseCode, isAbnormalClose } from '@/console/socket'
import { DIAGNOSTIC_HELP } from '@/types/async'
import { clearAccountDisabled, reportAccountDisabled } from '@/api/accountDisabled'
import { FakeWebSocket } from './fakeWebSocket'

const rfb = vi.hoisted(() => {
  class FakeRfb {
    static instances: FakeRfb[] = []
    listeners = new Map<string, (event: CustomEvent) => void>()
    disconnect = vi.fn()
    constructor(readonly target: Element, readonly channel: FakeWebSocket) {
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

vi.mock('@novnc/novnc/lib/rfb', () => ({ default: rfb.FakeRfb }))

/** Node 20 in this repo has no Promise.withResolvers. */
function delay(ms: number): Promise<void> {
  return new Promise((resolve) => { setTimeout(resolve, ms) })
}

const CLOSE_CASES: Array<[{ code: number; reason: string }, string | undefined]> = [
  [{ code: 4401, reason: 'account_disabled' }, 'account_disabled'],
  [{ code: 4401, reason: 'unauthenticated' }, 'CONSOLE_EXPIRED'],
  [{ code: 4403, reason: 'forbidden' }, 'CONSOLE_DENIED'],
  [{ code: 4404, reason: 'gone' }, 'CONSOLE_GONE'],
  // No close frame: the portal disposed the socket before the Gateway's frame arrived.
  [{ code: 1005, reason: '' }, ABNORMAL_CLOSE_CODE],
  [{ code: 1006, reason: '' }, ABNORMAL_CLOSE_CODE],
  [{ code: 1011, reason: 'tunnel_upstream_unavailable' }, ABNORMAL_CLOSE_CODE],
  [{ code: 1000, reason: 'closed' }, undefined],
]

beforeEach(() => {
  FakeWebSocket.instances.length = 0
  rfb.FakeRfb.instances.length = 0
  vi.stubGlobal('WebSocket', FakeWebSocket)
  sessionStorage.clear()
})

afterEach(() => {
  vi.unstubAllGlobals()
  clearAccountDisabled()
})

describe('gatewayCloseCode', () => {
  it.each(CLOSE_CASES)('classifies close %o as %s', (close, expected) => {
    expect(gatewayCloseCode(close)).toBe(expected)
  })

  it('treats only a missing frame, an ended transport and an unavailable upstream as abnormal', () => {
    expect([1005, 1006, 1011].map((code) => isAbnormalClose({ code, reason: '' }))).toEqual([true, true, true])
    expect(isAbnormalClose({ code: 1000, reason: 'closed' })).toBe(false)
    expect(isAbnormalClose({ code: 4401, reason: 'account_disabled' })).toBe(false)
  })

  it('reads 4401 as the disabled account once the tab already holds that refusal', () => {
    reportAccountDisabled('req-1')
    expect(gatewayCloseCode({ code: 4401, reason: '' })).toBe('account_disabled')
  })
})

describe('the manual section every console diagnostic links to', () => {
  it('has the anchor the upstream-unavailable help link points at', () => {
    const manual = readFileSync(resolve(__dirname, '../../docs/usage/student.md'), 'utf8')
    const href = DIAGNOSTIC_HELP[ABNORMAL_CLOSE_CODE]
    expect(href).toBe('/help/student#console_upstream_unavailable')
    expect(manual).toContain(`{#${href.split('#')[1]}}`)
  })
})

describe('NoVncConsole when the socket ends without a close frame', () => {
  it('reports the close itself when noVNC never emits disconnect', async () => {
    vi.useFakeTimers()
    try {
      const states: Array<[string, string | undefined]> = []
      const wrapper = mount(NoVncConsole, {
        props: { target: { connectUrl: '/connect/consoles/c-1' } },
        attrs: { onStateChange: (state: string, code?: string) => states.push([state, code]) },
      })
      rfb.FakeRfb.instances[0].dispatch('connect')
      expect(states).toEqual([['connecting', undefined], ['open', undefined]])

      FakeWebSocket.instances[0].serverClose(1005, '')
      await vi.advanceTimersByTimeAsync(300)

      expect(states.at(-1)).toEqual(['closed', ABNORMAL_CLOSE_CODE])
      wrapper.unmount()
    } finally {
      vi.useRealTimers()
    }
  })

  it('keeps noVNC\'s own clean disconnect authoritative and emits once', async () => {
    const states: Array<[string, string | undefined]> = []
    const wrapper = mount(NoVncConsole, {
      props: { target: { connectUrl: '/connect/consoles/c-2' } },
      attrs: { onStateChange: (state: string, code?: string) => states.push([state, code]) },
    })
    const instance = rfb.FakeRfb.instances[0]
    instance.dispatch('connect')

    instance.channel.serverClose(4401, 'account_disabled')
    instance.dispatch('disconnect', { clean: false })
    await flushPromises()
    await delay(300)

    expect(states.filter(([state]) => state === 'closed')).toEqual([['closed', 'account_disabled']])
    wrapper.unmount()
  })
})
