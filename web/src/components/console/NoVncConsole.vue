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
import RFB from '@novnc/novnc/lib/rfb'
import type { ConsoleTarget } from '@/composables/useConsoleSession'
import { gatewayCloseCode } from '@/console/socket'

interface Props {
  /** Gateway connect location; the one-use handoff secret rides in its HttpOnly cookie. */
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
let connected = false
let connectTimer: ReturnType<typeof setTimeout> | null = null

// If the upstream never completes the WebSocket handshake (e.g. an
// unavailable proxy), surface a stable diagnostic instead of hanging on a
// black canvas forever.
const CONNECT_TIMEOUT_MS = 5000

function toWebSocketUrl(locator: string): string {
  const base = new URL(locator, window.location.origin)
  base.protocol = base.protocol === 'https:' ? 'wss:' : 'ws:'
  return base.toString()
}

function clearConnectTimer() {
  if (connectTimer) clearTimeout(connectTimer)
  connectTimer = null
}

onMounted(() => {
  if (!rfbEl.value) return
  emit('stateChange', 'connecting')
  connectTimer = setTimeout(() => {
    if (!connected) {
      state.value = 'error'
      emit('stateChange', 'error', 'CONSOLE_UPSTREAM_UNAVAILABLE')
    }
  }, CONNECT_TIMEOUT_MS)
  try {
    // The socket is opened here, not by noVNC, so the Gateway's close code and
    // reason (4401 account_disabled, 4403, 4404) reach the page.
    const url = toWebSocketUrl(props.target.connectUrl)
    const socket = props.target.subprotocol ? new WebSocket(url, props.target.subprotocol) : new WebSocket(url)
    let closeCode: string | undefined
    // Registered before noVNC attaches, so it runs before noVNC's `disconnect`.
    socket.addEventListener('close', (event) => {
      closeCode = gatewayCloseCode(event)
    })
    // The handoff secret rides in a path-scoped HttpOnly cookie; no VNC
    // password or credential is ever requested from or shown to the browser.
    rfb = new RFB(rfbEl.value, socket)
    rfb.addEventListener('connect', () => {
      connected = true
      state.value = 'open'
      clearConnectTimer()
      emit('stateChange', 'open')
    })
    rfb.addEventListener('disconnect', (e) => {
      clearConnectTimer()
      state.value = 'closed'
      const detail = (e as CustomEvent<{ clean?: boolean }>).detail
      emit('stateChange', 'closed', closeCode ?? (detail?.clean ? undefined : 'CONSOLE_UPSTREAM_UNAVAILABLE'))
    })
    rfb.addEventListener('securityfailure', (e) => {
      clearConnectTimer()
      state.value = 'error'
      const detail = (e as CustomEvent<{ reason?: number }>).detail
      emit('stateChange', 'error', detail?.reason === 1 ? 'CONSOLE_DENIED' : 'CONSOLE_UPSTREAM_UNAVAILABLE')
    })
  } catch {
    clearConnectTimer()
    state.value = 'error'
    emit('stateChange', 'error', 'CONSOLE_UPSTREAM_UNAVAILABLE')
  }
})

onBeforeUnmount(() => {
  clearConnectTimer()
  rfb?.disconnect()
  rfb = null
})
</script>

<style scoped>
.novnc-console {
  width: 100%;
  min-height: 320px;
  border-radius: var(--md-sys-shape-medium);
  overflow: hidden;
  background: #000;
}

.novnc-host {
  width: 100%;
  height: 100%;
  min-height: 320px;
}
</style>
