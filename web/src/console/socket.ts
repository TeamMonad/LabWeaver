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

import { accountDisabled, reportAccountDisabled } from '@/api/accountDisabled'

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
 * Gateway close codes: 4401 the login session expired (sign in again) or, with
 * reason `account_disabled`, the account was disabled (signing in cannot help),
 * 4403 the account may no longer use this console, 4404 the console is gone.
 */
const CLOSE_CODES: Record<number, string> = {
  4401: 'CONSOLE_EXPIRED',
  4403: 'CONSOLE_DENIED',
  4404: 'CONSOLE_GONE',
}

/**
 * The diagnostic code of a Gateway close of a terminal, serial or VNC stream.
 * A disabled account is reported like its REST refusal, so the shell shows it.
 *
 * The Gateway can close a stream with the plain `unauthenticated` reason while
 * the account is disabled: it may have revoked this browser session with its
 * first `account_disabled` answer before the stream's own recheck learned the
 * reason. Signing in again cannot help in that state, so a 4401 on a tab that
 * already holds the refusal is reported as that refusal instead of an expired
 * login.
 */
export function gatewayCloseCode(close: { code: number; reason: string }): string | undefined {
  if (close.code === 4401 && (close.reason === 'account_disabled' || accountDisabled.value)) {
    // The first refusal keeps its request id; a later close does not overwrite it.
    if (!accountDisabled.value) reportAccountDisabled()
    return 'account_disabled'
  }
  return CLOSE_CODES[close.code]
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
    handlers.onStateChange('closed', gatewayCloseCode(event))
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
