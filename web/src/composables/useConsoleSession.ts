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
  let retryTimer: ReturnType<typeof setTimeout> | null = null
  let activeFactory: ConsoleSocketFactory = createWebSocketConsoleSocket
  const isOpen = computed(() => status.value === 'open')
  const onDataHandlers: Array<(data: string | ArrayBuffer) => void> = []
  function onData(handler: (data: string | ArrayBuffer) => void) {
    onDataHandlers.push(handler)
  }
  function clearRetry() {
    if (retryTimer !== null) {
      clearTimeout(retryTimer)
      retryTimer = null
    }
  }
  function openAttempt(next: ConsoleTarget, factory: ConsoleSocketFactory, attempt: number) {
    clearRetry()
    let wasOpen = false
    status.value = 'connecting'
    const opened = factory(next.connectUrl, next.subprotocol, {
      onStateChange(state, code) {
        if (socket !== opened) return
        if (state === 'open') {
          wasOpen = true
          diagnostic.value = null
          status.value = 'open'
        } else if (state === 'closed') {
          const mapped = (code && CLOSED_STATUS[code]) || 'closed'
          if (wasOpen && mapped === 'closed' && attempt < 3) {
            status.value = 'connecting'
            retryTimer = setTimeout(() => {
              if (socket === opened && target.value === next) {
                openAttempt(next, factory, attempt + 1)
              }
            }, 1000 * 2 ** attempt)
            return
          }
          status.value = mapped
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
  async function connect(next: ConsoleTarget, injectedFactory?: ConsoleSocketFactory) {
    disconnect()
    target.value = next
    diagnostic.value = null
    activeFactory = injectedFactory ?? createWebSocketConsoleSocket
    openAttempt(next, activeFactory, 0)
  }
  function send(data: string | ArrayBuffer) {
    socket?.send(data)
  }
  function sendResize(cols: number, rows: number) {
    socket?.sendResize(cols, rows)
  }
  function disconnect() {
    clearRetry()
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
