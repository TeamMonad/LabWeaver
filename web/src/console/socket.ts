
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
export function toWebSocketUrl(locator: string): string {
  const base = new URL(locator, window.location.origin)
  base.protocol = base.protocol === 'https:' ? 'wss:' : 'ws:'
  return base.toString()
}
const CLOSE_CODES: Record<number, string> = {
  4401: 'CONSOLE_EXPIRED',
  4403: 'CONSOLE_DENIED',
  4404: 'CONSOLE_GONE',
}
/** Upstream could not be reached, or the socket ended without a close frame. */
export const ABNORMAL_CLOSE_CODE = 'CONSOLE_UPSTREAM_UNAVAILABLE'
/** 1005 no close frame, 1006 transport ended, 1011 upstream unavailable. */
export function isAbnormalClose(close: { code: number; reason: string }): boolean {
  return close.code === 1005 || close.code === 1006 || close.code === 1011
}
export function gatewayCloseCode(close: { code: number; reason: string }): string | undefined {
  if (close.code === 4401 && (close.reason === 'account_disabled' || accountDisabled.value)) {
    if (!accountDisabled.value) reportAccountDisabled()
    return 'account_disabled'
  }
  return CLOSE_CODES[close.code] ?? (isAbnormalClose(close) ? ABNORMAL_CLOSE_CODE : undefined)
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
