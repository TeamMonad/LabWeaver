import { computed, reactive, ref } from 'vue'
import { createWebSocketConsoleSocket, type ConsoleSocket, type ConsoleSocketFactory } from '@/console/socket'
import { makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
export type ConsoleSessionStatus =
  | 'idle'
  | 'connecting'
  | 'open'
  | 'closed'
  | 'expired'
  | 'denied'
  | 'disabled'
  | 'gone'
  | 'error'
const CLOSED_STATUS: Record<string, ConsoleSessionStatus> = {
  CONSOLE_EXPIRED: 'expired',
  CONSOLE_DENIED: 'denied',
  CONSOLE_GONE: 'gone',
  account_disabled: 'disabled',
}
export interface ConsoleTarget {
  connectUrl: string
  subprotocol?: string
}
export function useConsoleSession() {
  const status = ref<ConsoleSessionStatus>('idle')
  const diagnostic = ref<DiagnosticViewModel | null>(null)
  const target = ref<ConsoleTarget | null>(null)
  let socket: ConsoleSocket | null = null
  const isOpen = computed(() => status.value === 'open')
  const onDataHandlers: Array<(data: string | ArrayBuffer) => void> = []
  function onData(handler: (data: string | ArrayBuffer) => void) {
    onDataHandlers.push(handler)
  }
  async function connect(next: ConsoleTarget, factory: ConsoleSocketFactory = createWebSocketConsoleSocket) {
    disconnect()
    target.value = next
    diagnostic.value = null
    status.value = 'connecting'
    const opened = factory(next.connectUrl, next.subprotocol, {
      onStateChange(state, code) {
        if (socket !== opened) return
        if (state === 'open') {
          diagnostic.value = null
          status.value = 'open'
        } else if (state === 'closed') {
          // Gateway consumes the handoff cookie once. Reconnecting requires a fresh
          // authorized handoff from the owning panel, not a replay of this URL.
          status.value = (code && CLOSED_STATUS[code]) || 'closed'
          if (status.value === 'disabled') diagnostic.value = makeDiagnostic('account_disabled', 'Account is disabled', false)
        } else if (state === 'error') {
          status.value = 'error'
          diagnostic.value = makeDiagnostic(code ?? 'CONSOLE_UPSTREAM_UNAVAILABLE', '终端连接不可用。', true)
        }
      },
      onData(data) {
        if (socket === opened) onDataHandlers.forEach((h) => h(data))
      },
    })
    socket = opened
  }
  function send(data: string | ArrayBuffer) {
    socket?.send(data)
  }
  function sendResize(cols: number, rows: number) {
    socket?.sendResize(cols, rows)
  }
  function disconnect() {
    const closing = socket
    socket = null
    closing?.close()
    status.value = 'idle'
  }
  return reactive({
    status,
    diagnostic,
    target,
    isOpen,
    connect,
    disconnect,
    send,
    sendResize,
    onData,
  })
}
