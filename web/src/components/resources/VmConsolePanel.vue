<template>
  <section class="vm-console-panel" :aria-label="kind === 'vnc' ? 'VNC 图形控制台' : '串口控制台'">
    <div class="panel-header">
      <span class="console-status" role="status" :data-testid="`console-status-${kind}`">{{ statusLabel }}</span>
      <button
        v-if="!target"
        type="button"
        class="filled-button small"
        :disabled="!canOpen || busy || !!refusal"
        :data-testid="`console-open-${kind}`"
        @click="open"
      >
        {{ kind === 'vnc' ? '打开 VNC' : '打开串口' }}
      </button>
      <template v-else>
        <button v-if="kind === 'vnc' && vncState === 'open'" type="button" class="outlined-button small" data-testid="console-ctrl-alt-del" @click="vncRef?.sendCtrlAltDel()">Ctrl+Alt+Del</button>
        <button v-if="!refusal" type="button" class="tonal-button small" :disabled="busy || !canOpen" :data-testid="`console-reconnect-${kind}`" @click="open">重新连接</button>
        <button type="button" class="outlined-button small" @click="close">断开</button>
      </template>
    </div>
    <p v-if="!canOpen" class="hint">{{ disabledReason }}</p>
    <p class="hint">
      {{ kind === 'vnc'
        ? '图形控制台连接到机器的显示器，可在登录界面输入用户名和密码。'
        : '串口控制台连接到 VM 的 ttyS0；按回车显示登录提示。窗口大小不会同步到 VM。' }}
      平台每 60 秒重新确认一次权限，失去权限后连接会被关闭。
    </p>
    <!-- A disabled account cannot sign in again: the refusal replaces every prompt to reconnect. -->
    <DiagnosticBanner v-if="refusal" :diagnostic="refusal" :data-testid="`console-account-disabled-${kind}`" />
    <DiagnosticBanner v-else-if="diagnostic" :diagnostic="diagnostic" @retry="open" />
    <NoVncConsole v-if="kind === 'vnc' && target" ref="vncRef" :key="target.connectUrl" :target="target" @state-change="onVncState" />
    <XtermConsole v-if="kind === 'serial' && target" ref="serialRef" :send="session.send" />
  </section>
</template>
<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { connectConsole, createResourceConsole } from '@labweaver/client-sdk'
import type { ConsoleKind } from '@labweaver/client-sdk'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import NoVncConsole from '@/components/console/NoVncConsole.vue'
import XtermConsole from '@/components/console/XtermConsole.vue'
import { useConsoleSession, type ConsoleTarget } from '@/composables/useConsoleSession'
import { accountDisabled } from '@/api/accountDisabled'
import { diagnosticFromError, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { idempotencyKey } from '@/utils/format'
const props = defineProps<{
  resourceId: string
  kind: ConsoleKind
  canOpen: boolean
  disabledReason: string
}>()
const session = useConsoleSession()
const target = ref<ConsoleTarget | null>(null)
const busy = ref(false)
const diagnostic = ref<DiagnosticViewModel | null>(null)
const vncState = ref<'idle' | 'connecting' | 'open' | 'closed' | 'error' | 'disabled'>('idle')
const serialRef = ref<{ handleData: (data: string | ArrayBuffer) => void } | null>(null)
const vncRef = ref<{ sendCtrlAltDel: () => void } | null>(null)
session.onData((data) => serialRef.value?.handleData(data))
const STATUS_LABEL: Record<string, string> = {
  idle: '未连接',
  connecting: '连接中…',
  open: '已连接',
  closed: '已断开',
  expired: '登录已过期',
  denied: '无权连接',
  disabled: '账号已停用',
  gone: '控制台已不存在',
  error: '连接失败',
}
const statusLabel = computed(() => (refusal.value ? '账号已停用' : STATUS_LABEL[props.kind === 'vnc' ? vncState.value : session.status]))
const refusal = computed<DiagnosticViewModel | null>(() => accountDisabled.value
  ?? ((props.kind === 'vnc' ? vncState.value : session.status) === 'disabled'
    ? diagnostic.value ?? makeDiagnostic('account_disabled', 'Account is disabled', false)
    : null))
function onVncState(state: 'connecting' | 'open' | 'closed' | 'error', code?: string) {
  if (code === 'account_disabled') {
    vncState.value = 'disabled'
    diagnostic.value = makeDiagnostic(code, 'Account is disabled', false)
    return
  }
  vncState.value = state
  if (state === 'error' || (state === 'closed' && code)) {
    diagnostic.value = makeDiagnostic(code ?? 'CONSOLE_UPSTREAM_UNAVAILABLE', code === 'CONSOLE_DENIED' ? '当前账号无权使用这个控制台。' : '图形控制台连接中断。', true)
  }
}
async function open() {
  if (busy.value || !props.canOpen || refusal.value) return
  busy.value = true
  diagnostic.value = null
  close()
  try {
    const created = await createResourceConsole({ path: { id: props.resourceId }, headers: { 'Idempotency-Key': idempotencyKey() }, body: { kind: props.kind } })
    if (created.error) {
      diagnostic.value = diagnosticFromError(created.error, 'VM_CONSOLE_CREATE_FAILED', '打开控制台失败。')
      return
    }
    const handoff = await connectConsole({ path: { consoleId: created.data.consoleId }, headers: { 'Idempotency-Key': idempotencyKey() } })
    if (handoff.error) {
      diagnostic.value = diagnosticFromError(handoff.error, 'VM_CONSOLE_CONNECT_FAILED', '连接控制台失败。')
      return
    }
    if (!handoff.data.connectUrl.startsWith('/connect/consoles/')) {
      diagnostic.value = makeDiagnostic('VM_CONSOLE_CONNECT_INVALID', '平台返回的控制台连接地址无效，未连接。', false)
      return
    }
    target.value = { connectUrl: handoff.data.connectUrl }
    if (props.kind === 'serial') await session.connect(target.value)
    else vncState.value = 'connecting'
  } finally {
    busy.value = false
  }
}
function close() {
  session.disconnect()
  target.value = null
  vncState.value = 'idle'
}
watch(() => session.status, (status) => {
  if ((status === 'error' || status === 'disabled') && session.diagnostic) diagnostic.value = session.diagnostic
})
watch(() => props.canOpen, (canOpen) => { if (!canOpen) close() })
onBeforeUnmount(close)
</script>
<style scoped>
.vm-console-panel { display: grid; gap: var(--space-3); }
.panel-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-2);
}
.console-status {
  display: inline-flex;
  align-items: center;
  padding: 2px var(--space-2);
  border-radius: var(--md-sys-shape-full);
  background: var(--md-sys-color-surface-container-high);
  color: var(--md-sys-color-on-surface);
  font: var(--md-sys-label-medium);
}
.hint { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
</style>
