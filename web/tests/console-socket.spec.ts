import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createWebSocketConsoleSocket, gatewayCloseCode } from '@/console/socket'
import { accountDisabled, clearAccountDisabled, reportAccountDisabled } from '@/api/accountDisabled'

class FakeWebSocket {
  static OPEN = 1
  static last: FakeWebSocket
  readyState = FakeWebSocket.OPEN
  binaryType = ''
  sent: Array<string | ArrayBuffer | ArrayBufferView> = []
  listeners = new Map<string, (event: never) => void>()
  constructor(public url: string, public protocol: string) { FakeWebSocket.last = this }
  addEventListener(name: string, listener: (event: never) => void) { this.listeners.set(name, listener) }
  send(value: string | ArrayBuffer | ArrayBufferView) { this.sent.push(value) }
  close = vi.fn()
}

describe('console WebSocket framing', () => {
  beforeEach(() => { vi.stubGlobal('WebSocket', FakeWebSocket) })

  it('encodes terminal input as binary and keeps resize as JSON control text', () => {
    const socket = createWebSocketConsoleSocket('/connect/console/opaque', 'labweaver.console.xterm.v1', {
      onStateChange: vi.fn(), onData: vi.fn(),
    })
    socket.send('pwd\r')
    socket.sendResize(120, 40)
    expect(FakeWebSocket.last.binaryType).toBe('arraybuffer')
    expect(ArrayBuffer.isView(FakeWebSocket.last.sent[0])).toBe(true)
    expect(Array.from(FakeWebSocket.last.sent[0] as Uint8Array)).toEqual([112, 119, 100, 13])
    expect(FakeWebSocket.last.sent[1]).toBe('{"type":"resize","cols":120,"rows":40}')
  })
})

describe('the diagnostic code of a Gateway close', () => {
  afterEach(() => {
    clearAccountDisabled()
    sessionStorage.clear()
  })

  it('reports a disabled account from its own close reason and holds the refusal', () => {
    expect(gatewayCloseCode({ code: 4401, reason: 'account_disabled' })).toBe('account_disabled')
    expect(accountDisabled.value?.code).toBe('account_disabled')
  })

  it('reports an expired login while this tab holds no refusal', () => {
    expect(gatewayCloseCode({ code: 4401, reason: 'unauthenticated' })).toBe('CONSOLE_EXPIRED')
    expect(accountDisabled.value).toBeNull()
  })

  it('reports the refusal this tab already holds instead of an expired login', () => {
    // The gateway revoked the session with its first answer, so this close only says `unauthenticated`.
    reportAccountDisabled('req-disabled')

    expect(gatewayCloseCode({ code: 4401, reason: 'unauthenticated' })).toBe('account_disabled')
    // The first refusal keeps its request id for support.
    expect(accountDisabled.value?.requestId).toBe('req-disabled')
  })

  it('keeps the codes of the other closes while a refusal is held', () => {
    reportAccountDisabled()

    expect(gatewayCloseCode({ code: 4403, reason: 'forbidden' })).toBe('CONSOLE_DENIED')
    expect(gatewayCloseCode({ code: 4404, reason: 'gone' })).toBe('CONSOLE_GONE')
    expect(gatewayCloseCode({ code: 1011, reason: 'upstream_unavailable' })).toBeUndefined()
  })
})
