import { describe, expect, it } from 'vitest'
import { useConsoleSession } from '@/composables/useConsoleSession'
import { createMockConsoleSocketFactory } from './consoleSocketMock'
import type { ConsoleSocketFactory, ConsoleSocketHandlers } from '@/console/socket'

const TARGET = { connectUrl: '/connect/terminals/0198f3a4-0000-7000-8000-000000000001' }

function factoryThat(states: Array<[Parameters<ConsoleSocketHandlers['onStateChange']>[0], string?]>): ConsoleSocketFactory {
  return (_locator, _subprotocol, handlers) => {
    queueMicrotask(() => {
      for (const [state, code] of states) handlers.onStateChange(state, code)
    })
    return {
      send: () => {},
      sendResize: () => {},
      close: () => {},
    }
  }
}

describe('useConsoleSession', () => {
  it('opens and receives data via an injected socket', async () => {
    const session = useConsoleSession()
    const received: string[] = []
    session.onData((d) => { if (typeof d === 'string') received.push(d) })
    await session.connect(TARGET, createMockConsoleSocketFactory())
    await new Promise((r) => setTimeout(r, 0))
    expect(session.status).toBe('open')
    expect(received.join('')).toContain('LabWeaver mock console')
  })

  it('opens the Gateway connect location without a subprotocol for terminals', async () => {
    const session = useConsoleSession()
    const opened: Array<[string, string | undefined]> = []
    await session.connect(TARGET, (locator, subprotocol, handlers) => {
      opened.push([locator, subprotocol])
      return factoryThat([])(locator, subprotocol, handlers)
    })
    expect(opened).toEqual([[TARGET.connectUrl, undefined]])
  })

  it('lets the panel obtain a fresh handoff after a live socket drops', async () => {
    const session = useConsoleSession()
    await session.connect(TARGET, factoryThat([['open'], ['closed', 'CONSOLE_UPSTREAM_UNAVAILABLE']]))
    expect(session.status).toBe('closed')
    await session.connect(TARGET, factoryThat([['open']]))
    expect(session.isOpen).toBe(true)
    session.disconnect()
    expect(session.status).toBe('idle')
  })

  it('maps closed-with-denied to denied status', async () => {
    const session = useConsoleSession()
    await session.connect(TARGET, factoryThat([['closed', 'CONSOLE_DENIED']]))
    await new Promise((r) => setTimeout(r, 0))
    expect(session.status).toBe('denied')
  })

  it('maps closed-with-expired to expired status', async () => {
    const session = useConsoleSession()
    await session.connect(TARGET, factoryThat([['closed', 'CONSOLE_EXPIRED']]))
    await new Promise((r) => setTimeout(r, 0))
    expect(session.status).toBe('expired')
  })

  it('maps socket error to error status with diagnostic', async () => {
    const session = useConsoleSession()
    await session.connect(TARGET, factoryThat([['error', 'CONSOLE_UPSTREAM_UNAVAILABLE']]))
    await new Promise((r) => setTimeout(r, 0))
    expect(session.status).toBe('error')
    expect(session.diagnostic?.code).toBe('CONSOLE_UPSTREAM_UNAVAILABLE')
  })

  it('ignores events of a socket it already replaced', async () => {
    const session = useConsoleSession()
    await session.connect(TARGET, factoryThat([['closed', 'CONSOLE_DENIED']]))
    await session.connect(TARGET, factoryThat([['open']]))
    await new Promise((r) => setTimeout(r, 0))
    expect(session.status).toBe('open')
  })
})

describe('createMockConsoleSocketFactory', () => {
  it('echoes input like a minimal shell', async () => {
    const factory = createMockConsoleSocketFactory()
    const received: string[] = []
    const socket = factory('/x', undefined, {
      onStateChange: () => {},
      onData: (d) => { if (typeof d === 'string') received.push(d) },
    })
    await new Promise((r) => setTimeout(r, 0))
    socket.send('ls')
    socket.send('\r')
    const text = received.join('')
    expect(text).toContain('LabWeaver mock console')
    expect(text).toContain('ls')
    expect(text).toContain('$')
  })
})
