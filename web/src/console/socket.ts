/**
 * Console WebSocket transport.
 *
 * The Gateway hands the browser a one-time connect location (a terminal's
 * `TerminalHandoff.connectUrl`); the handoff secret rides in a path-scoped
 * HttpOnly cookie and is never part of the URL or response body. A
 * subprotocol is only requested when the endpoint defines one (noVNC); the
 * terminal endpoint defines none. Tests may inject a socket factory through
 * the public interface when the upstream proxy is unavailable.
 */

export type ConsoleSocketState =
  | 'connecting'
  | 'open'
  | 'closed'
  | 'error'

export interface ConsoleSocketHandlers {
  onStateChange: (state: ConsoleSocketState, diagnosticCode?: string) => void
  onData: (data: string | ArrayBuffer) => void
}

export interface ConsoleSocket {
  send: (data: string | ArrayBuffer) => void
  sendResize: (cols: number, rows: number) => void
  close: () => void
}

export interface ConsoleSocketFactory {
  (locator: string, subprotocol: string | undefined, handlers: ConsoleSocketHandlers): ConsoleSocket
}

function toWebSocketUrl(locator: string): string {
  const base = new URL(locator, window.location.origin)
  base.protocol = base.protocol === 'https:' ? 'wss:' : 'ws:'
  return base.toString()
}

/**
 * Gateway close codes: 4401 the login session expired (sign in again), 4403
 * the account may no longer use this terminal, 4404 the terminal is gone.
 */
const CLOSE_CODES: Record<number, string> = {
  4401: 'CONSOLE_EXPIRED',
  4403: 'CONSOLE_DENIED',
  4404: 'CONSOLE_GONE',
}

export function createWebSocketConsoleSocket(
  locator: string,
  subprotocol: string | undefined,
  handlers: ConsoleSocketHandlers,
): ConsoleSocket {
  const url = toWebSocketUrl(locator)
  const ws = subprotocol ? new WebSocket(url, subprotocol) : new WebSocket(url)
  ws.binaryType = 'arraybuffer'
  const encoder = new TextEncoder()

  ws.addEventListener('open', () => handlers.onStateChange('open'))
  ws.addEventListener('message', (event) => {
    handlers.onData(event.data as string | ArrayBuffer)
  })
  ws.addEventListener('error', () => handlers.onStateChange('error', 'CONSOLE_UPSTREAM_UNAVAILABLE'))
  ws.addEventListener('close', (event) => {
    handlers.onStateChange('closed', CLOSE_CODES[event.code])
  })

  return {
    send(data) {
      if (ws.readyState === WebSocket.OPEN) {
        ws.send(typeof data === 'string' ? encoder.encode(data) : data)
      }
    },
    sendResize(cols, rows) {
      if (ws.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ type: 'resize', cols, rows }))
      }
    },
    close() {
      ws.close(1000)
    },
  }
}
