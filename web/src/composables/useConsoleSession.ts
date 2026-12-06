import { computed, reactive, ref } from 'vue'
import { createWebSocketConsoleSocket, type ConsoleSocket, type ConsoleSocketFactory } from '@/console/socket'
import { makeDiagnostic, type DiagnosticViewModel } from '@/types/async'

export type ConsoleSessionStatus =
  | 'idle'
  | 'connecting'
  | 'open'
  | 'closed'
  /** The login session expired; sign in again. */
  | 'expired'
  | 'denied'
  /** The account was disabled; signing in again cannot help. */
  | 'disabled'
  /** The terminal no longer exists. */
  | 'gone'
  | 'error'

const CLOSED_STATUS: Record<string, ConsoleSessionStatus> = {
  CONSOLE_EXPIRED: 'expired',
  CONSOLE_DENIED: 'denied',
  CONSOLE_GONE: 'gone',
  account_disabled: 'disabled',
}

/** Where to open the WebSocket: a Gateway connect location, never a credential URL. */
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

  async function connect(next: ConsoleTarget, injectedFactory?: ConsoleSocketFactory) {
    disconnect()
    target.value = next
    diagnostic.value = null
    status.value = 'connecting'
    const factory = injectedFactory ?? createWebSocketConsoleSocket
    const opened = factory(next.connectUrl, next.subprotocol, {
      onStateChange(state, code) {
        // Events of a socket this session already replaced change nothing.
        if (socket !== opened) return
        if (state === 'open') {
          status.value = 'open'
        } else if (state === 'closed') {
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
