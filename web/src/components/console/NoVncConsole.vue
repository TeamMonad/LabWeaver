<template>
  <div class="novnc-console">
    <p class="sr-only" role="status" aria-live="polite" data-testid="novnc-connection-state">
      {{ accessibleState }}
    </p>
    <div ref="rfbEl" class="novnc-host" />
  </div>
</template>
<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import type RFB from '@novnc/novnc/lib/rfb'
import type { ConsoleTarget } from '@/composables/useConsoleSession'
import { gatewayCloseCode, ABNORMAL_CLOSE_CODE, toWebSocketUrl } from '@/console/socket'
interface Props {
  target: ConsoleTarget
}
const props = defineProps<Props>()
const emit = defineEmits<{
  stateChange: [state: 'connecting' | 'open' | 'closed' | 'error', diagnosticCode?: string]
}>()
const rfbEl = ref<HTMLDivElement | null>(null)
const state = ref<'connecting' | 'open' | 'closed' | 'error'>('connecting')
const accessibleState = computed(() => ({
  connecting: '图形控制台正在连接',
  open: '图形控制台已连接',
  closed: '图形控制台已断开',
  error: '图形控制台连接失败',
}[state.value]))
let rfb: RFB | null = null
let disposed = false
let connected = false
let connectTimer: ReturnType<typeof setTimeout> | null = null
let closeTimer: ReturnType<typeof setTimeout> | null = null
const CONNECT_TIMEOUT_MS = 5000
// noVNC takes over the socket and normally reports the close itself; when it does
// not (a socket disposed before the close frame arrives), classify it here instead
// of leaving the panel on a reasonless "已断开".
const CLOSE_FALLBACK_MS = 250
function clearConnectTimer() {
  if (connectTimer) clearTimeout(connectTimer)
  connectTimer = null
}
function clearCloseTimer() {
  if (closeTimer) clearTimeout(closeTimer)
  closeTimer = null
}
onMounted(async () => {
  if (!rfbEl.value) return
  emit('stateChange', 'connecting')
  connectTimer = setTimeout(() => {
    if (!connected) {
      state.value = 'error'
      emit('stateChange', 'error', ABNORMAL_CLOSE_CODE)
    }
  }, CONNECT_TIMEOUT_MS)
  try {
    const { default: RfbCtor } = await import('@novnc/novnc/lib/rfb')
    if (disposed || !rfbEl.value) return
    const url = toWebSocketUrl(props.target.connectUrl)
    const socket = props.target.subprotocol ? new WebSocket(url, props.target.subprotocol) : new WebSocket(url)
    let closeCode: string | undefined
    socket.addEventListener('close', (event) => {
      closeCode = gatewayCloseCode(event)
      clearCloseTimer()
      closeTimer = setTimeout(() => {
        state.value = 'closed'
        emit('stateChange', 'closed', closeCode ?? ABNORMAL_CLOSE_CODE)
      }, CLOSE_FALLBACK_MS)
    })
    rfb = new RfbCtor(rfbEl.value, socket)
    if ('scaleViewport' in rfb) rfb.scaleViewport = true
    if ('resizeSession' in rfb) rfb.resizeSession = true
    rfb.addEventListener('connect', () => {
      connected = true
      state.value = 'open'
      clearConnectTimer()
      emit('stateChange', 'open')
    })
    rfb.addEventListener('disconnect', (e) => {
      clearConnectTimer()
      clearCloseTimer()
      state.value = 'closed'
      const detail = (e as CustomEvent<{ clean?: boolean }>).detail
      emit('stateChange', 'closed', closeCode ?? (detail?.clean ? undefined : ABNORMAL_CLOSE_CODE))
    })
    rfb.addEventListener('securityfailure', (e) => {
      clearConnectTimer()
      clearCloseTimer()
      state.value = 'error'
      const detail = (e as CustomEvent<{ reason?: number }>).detail
      emit('stateChange', 'error', detail?.reason === 1 ? 'CONSOLE_DENIED' : ABNORMAL_CLOSE_CODE)
    })
  } catch {
    clearConnectTimer()
    state.value = 'error'
    emit('stateChange', 'error', ABNORMAL_CLOSE_CODE)
  }
})
onBeforeUnmount(() => {
  disposed = true
  clearConnectTimer()
  clearCloseTimer()
  const current = rfb
  rfb = null
  if (current) {
    try {
      current.disconnect()
    } catch {
      // noVNC throws if disconnect() runs after its RFB socket already closed.
    }
  }
})
function sendCtrlAltDel() {
  try {
    const candidate = rfb as (RFB & { sendCtrlAltDel?: () => void }) | null
    candidate?.sendCtrlAltDel?.()
  } catch {
    // Ignore when disconnected.
  }
}
defineExpose({ sendCtrlAltDel })
</script>
<style scoped>
.novnc-console {
  width: 100%;
  min-height: 480px;
  height: min(65vh, 720px);
  border-radius: var(--md-sys-shape-medium);
  overflow: hidden;
  background: #000;
}
.novnc-host { width: 100%; height: 100%; min-height: 480px; }
</style>
