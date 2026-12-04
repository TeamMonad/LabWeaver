<template>
  <section class="terminal-panel" aria-labelledby="sandbox-terminal-title">
    <header class="panel-header">
      <h2 id="sandbox-terminal-title">终端</h2>
      <div class="panel-actions">
        <span class="terminal-status" role="status" data-testid="terminal-status">{{ statusLabel }}</span>
        <button
          v-if="!terminal"
          type="button"
          class="filled-button small"
          :disabled="!canOpen || busy || !!refusal"
          data-testid="terminal-open"
          @click="openTerminal"
        >
          打开终端
        </button>
        <template v-else>
          <button
            v-if="!refusal && session.status !== 'open' && session.status !== 'connecting' && session.status !== 'disabled'"
            type="button"
            class="tonal-button small"
            :disabled="busy || !canOpen"
            data-testid="terminal-reconnect"
            @click="connect"
          >
            重新连接
          </button>
          <button
            v-if="session.status === 'open' || session.status === 'connecting'"
            type="button"
            class="outlined-button small"
            data-testid="terminal-disconnect"
            @click="session.disconnect()"
          >
            断开
          </button>
        </template>
      </div>
    </header>
    <p class="panel-note">
      终端与命令执行使用同一个 /workspace 目录，同时修改同一文件可能互相覆盖。终端不进入命令排队；断开或刷新页面后，重新连接会回到同一个 tmux 会话。
    </p>
    <p v-if="terminal" class="panel-meta">
      终端 <code>{{ terminal.terminalId }}</code> · tmux 会话 <code>{{ terminal.session }}</code>
    </p>
    <!-- A disabled account cannot sign in again: the refusal replaces every prompt to reconnect or to sign in. -->
    <DiagnosticBanner v-if="refusal" :diagnostic="refusal" data-testid="terminal-account-disabled" />
    <template v-else>
      <DiagnosticBanner v-if="diagnostic" :diagnostic="diagnostic" @retry="terminal ? connect() : openTerminal()" />
      <div v-if="terminal && session.status === 'expired'" class="panel-alert" role="alert" data-testid="terminal-expired">
        <span>登录已过期，终端连接已关闭。tmux 会话仍在运行，重新登录后可以继续连接。</span>
        <button type="button" class="filled-button small" @click="auth.login()">重新登录</button>
      </div>
      <p v-else-if="terminal && session.status === 'denied'" class="panel-alert" role="alert">当前账号已无权使用这个终端。</p>
      <p v-else-if="goneNotice" class="panel-alert" role="alert">终端已不存在（会话已删除或终端已关闭）。可以重新打开一个新终端。</p>
    </template>
    <XtermConsole
      v-if="terminal"
      ref="consoleRef"
      :send="session.send"
      :send-resize="session.sendResize"
    />
  </section>
</template>

<script setup lang="ts">
import { computed, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import { connectTerminal, createSandboxTerminal, getResourceTerminal } from '@labweaver/client-sdk'
import type { Terminal } from '@labweaver/client-sdk'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import XtermConsole from '@/components/console/XtermConsole.vue'
import { useAuth } from '@/composables/useAuth'
import { useConsoleSession } from '@/composables/useConsoleSession'
import { accountDisabled } from '@/api/accountDisabled'
import { diagnosticFromError, extractProblemDetails, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { idempotencyKey } from '@/utils/format'

const props = defineProps<{
  sandboxId: string
  actorId: string
  /** The sandbox is ready and the viewer may write. */
  canOpen: boolean
}>()

const session = useConsoleSession()
const auth = useAuth()
const goneNotice = ref(false)
const terminal = shallowRef<Terminal | null>(null)
const busy = ref(false)
const diagnostic = ref<DiagnosticViewModel | null>(null)
const consoleRef = ref<InstanceType<typeof XtermConsole> | null>(null)

session.onData((data) => consoleRef.value?.handleData(data))

const STATUS_LABEL: Record<string, string> = {
  idle: '未连接',
  connecting: '连接中…',
  open: '已连接',
  closed: '已断开',
  expired: '登录已过期',
  denied: '无权连接',
  disabled: '账号已停用',
  gone: '终端已不存在',
  error: '连接失败',
}
const statusLabel = computed(() => (refusal.value ? '账号已停用' : terminal.value ? STATUS_LABEL[session.status] : '未打开'))

/**
 * The account was disabled: the Gateway closed this stream for that reason, or
 * the shell already holds the refusal this tab was answered with (the Gateway
 * may have revoked the session before the stream's own recheck learned why).
 * Reconnecting or signing in again cannot help, so this refusal replaces every
 * prompt to reconnect or to sign in.
 */
const refusal = computed<DiagnosticViewModel | null>(() => accountDisabled.value ?? (session.status === 'disabled' ? session.diagnostic : null))

/** The terminal of this sandbox in this tab, so a refresh reattaches the same tmux session. */
const storageKey = computed(() => `labweaver.sandbox-terminal:${props.actorId}:${props.sandboxId}`)

function rememberTerminal(value: Terminal | null) {
  try {
    if (value) window.sessionStorage.setItem(storageKey.value, value.terminalId)
    else window.sessionStorage.removeItem(storageKey.value)
  } catch {
    // Storage unavailable: the terminal is still reachable from this page.
  }
}

async function restoreTerminal() {
  let terminalId: string | null = null
  try {
    terminalId = window.sessionStorage.getItem(storageKey.value)
  } catch {
    terminalId = null
  }
  if (!terminalId) return
  const result = await getResourceTerminal({ path: { terminalId } })
  if (result.error) {
    // Deleted with the sandbox or no longer authorized: open a new one on request.
    rememberTerminal(null)
    return
  }
  terminal.value = result.data
}

async function openTerminal() {
  if (busy.value) return
  busy.value = true
  diagnostic.value = null
  try {
    const result = await createSandboxTerminal({
      path: { id: props.sandboxId },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: {},
    })
    if (result.error) {
      diagnostic.value = diagnosticFromError(result.error, 'SANDBOX_TERMINAL_CREATE_FAILED', '打开终端失败。')
      return
    }
    goneNotice.value = false
    terminal.value = result.data
    rememberTerminal(result.data)
  } finally {
    busy.value = false
  }
  await connect()
}

/** Each connection asks the Gateway for a new one-use handoff; authorization is checked again every time. */
async function connect() {
  const current = terminal.value
  if (!current || busy.value) return
  busy.value = true
  diagnostic.value = null
  try {
    const result = await connectTerminal({ path: { terminalId: current.terminalId } })
    if (terminal.value !== current) return
    if (result.error) {
      const status = extractProblemDetails(result.error)?.status
      if (status === 404 || status === 410) {
        terminal.value = null
        rememberTerminal(null)
      }
      diagnostic.value = diagnosticFromError(result.error, 'SANDBOX_TERMINAL_CONNECT_FAILED', '连接终端失败。')
      return
    }
    if (!result.data.connectUrl.startsWith('/connect/terminals/')) {
      diagnostic.value = makeDiagnostic('SANDBOX_TERMINAL_CONNECT_INVALID', '平台返回的终端连接地址无效，未连接。', false)
      return
    }
    await session.connect({ connectUrl: result.data.connectUrl })
  } finally {
    busy.value = false
  }
}

watch(() => session.status, (status) => {
  if (status === 'error' && session.diagnostic) diagnostic.value = session.diagnostic
  if (status === 'gone') {
    // The tmux session is gone with its terminal; a new one must be opened.
    terminal.value = null
    rememberTerminal(null)
    goneNotice.value = true
  }
  if (status === 'open') goneNotice.value = false
})

void restoreTerminal()
onBeforeUnmount(() => session.disconnect())
</script>

<style scoped>
.terminal-panel {
  display: grid;
  gap: var(--space-3);
}

.panel-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-3);
}

.panel-header h2 {
  font: var(--md-sys-title-medium);
}

.panel-actions {
  display: flex;
  align-items: center;
  gap: var(--space-2);
}

.panel-alert {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
  padding: var(--space-3);
  border-radius: var(--md-sys-shape-small);
  background: var(--md-sys-color-surface-container-low);
  font: var(--md-sys-body-small);
}

.terminal-status,
.panel-note,
.panel-meta {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}
</style>
