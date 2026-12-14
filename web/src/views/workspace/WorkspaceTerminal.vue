<template>
  <p
    v-if="resourceId"
    class="hint"
  >
    工作目录 /workspace 由项目共享，请勿覆盖其他成员的文件。关闭窗口只断开连接，不停止容器。
  </p>
  <p role="status">
    {{ busy ? '正在打开终端…' : labels[session.status] }}
  </p>
  <DiagnosticBanner
    v-if="failure"
    :diagnostic="failure"
    :retryable="false"
  />
  <button
    v-if="!busy && !session.isOpen && session.status !== 'connecting' && !accountDisabled"
    type="button"
    class="outlined-button"
    @click="resourceId ? open() : emit('reconnect')"
  >
    重新连接
  </button>
  <XtermConsole
    ref="consoleRef"
    :send="session.send"
    :send-resize="resize"
  />
</template>
<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { connectTerminal, createResourceTerminal } from '@labweaver/client-sdk'
import { accountDisabled } from '@/api/accountDisabled'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import XtermConsole from '@/components/console/XtermConsole.vue'
import { useConsoleSession } from '@/composables/useConsoleSession'
import { diagnosticFromError, extractProblemDetails, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { idempotencyKey } from '@/utils/format'
const props = defineProps<
  | { resourceId: string; piTerminalId?: never }
  | { piTerminalId: string; resourceId?: never }
>()
const emit = defineEmits<{ reconnect: [] }>()
const labels = {
  idle: '未连接', connecting: '正在连接…', open: '已连接', closed: '已断开', error: '连接失败',
  expired: '登录已过期，请重新登录。', denied: '当前账号无权连接。', disabled: '账号已停用。', gone: '终端已关闭，请重新打开。',
}
const session = useConsoleSession()
const consoleRef = ref<{ handleData: (data: string | ArrayBuffer) => void }>()
const busy = ref(false)
const error = ref<DiagnosticViewModel | null>(null)
const failure = computed(() => accountDisabled.value ?? error.value ?? session.diagnostic)
let terminalId = props.piTerminalId
let disposed = false
session.onData((data) => consoleRef.value?.handleData(data))
// xterm's first fit typically precedes the WebSocket handshake.
let dimensions: [number, number] | undefined
function resize(cols: number, rows: number) {
  dimensions = [cols, rows]
  if (session.isOpen) session.sendResize(cols, rows)
}
watch(() => session.isOpen, (open) => {
  if (open && dimensions) session.sendResize(...dimensions)
})
async function open() {
  if (busy.value || accountDisabled.value) return
  busy.value = true
  error.value = null
  try {
    if (props.resourceId && (!terminalId || session.status === 'gone')) {
      const created = await createResourceTerminal({ path: { id: props.resourceId }, headers: { 'Idempotency-Key': idempotencyKey() }, body: {} })
      if (disposed || accountDisabled.value) return
      if (created.error) throw created.error
      terminalId = created.data.terminalId
    }
    if (!terminalId) {
      error.value = makeDiagnostic('WORKSPACE_TERMINAL_MISSING', '终端尚不可用，请重新查看会话状态。')
      return
    }
    const result = await connectTerminal({ path: { terminalId } })
    if (disposed || accountDisabled.value) return
    if (result.error) {
      if ([404, 410].includes(result.error.status)) terminalId = undefined
      throw result.error
    }
    const { connectUrl } = result.data
    if (connectUrl !== `/connect/terminals/${terminalId}`) {
      error.value = makeDiagnostic('WORKSPACE_TERMINAL_INVALID', '返回的终端连接地址无效，未连接。')
      return
    }
    await session.connect({ connectUrl })
  } catch (cause) {
    const problem = extractProblemDetails(cause)
    error.value = props.resourceId
      ? diagnosticFromError(cause, 'WORKSPACE_TERMINAL_FAILED', '无法打开终端，请确认容器正在运行后重试。')
      : makeDiagnostic(problem?.diagnosticCode ?? 'WORKSPACE_TERMINAL_FAILED', '无法连接原生 pi，请查看会话状态后重新连接。', false, problem)
  } finally {
    busy.value = false
  }
}
onMounted(open)
onBeforeUnmount(() => {
  disposed = true
  session.disconnect()
})
</script>
