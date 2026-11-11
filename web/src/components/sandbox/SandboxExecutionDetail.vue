<template>
  <section class="execution-detail md-card-filled" aria-labelledby="execution-detail-title" data-testid="sandbox-execution-detail">
    <header class="detail-header">
      <h3 id="execution-detail-title">执行 <code>{{ execution.executionId }}</code></h3>
      <div class="detail-actions">
        <button
          v-if="!finished"
          type="button"
          class="outlined-button small danger-button"
          :disabled="!writable || cancelling || current.cancelRequested"
          data-testid="sandbox-execution-cancel"
          @click="cancel"
        >
          {{ current.cancelRequested ? '已请求取消' : cancelling ? '取消中…' : '取消' }}
        </button>
        <button type="button" class="text-button small" @click="$emit('close')">关闭</button>
      </div>
    </header>

    <dl class="facts">
      <div><dt>状态</dt><dd><GcpStatusPill :state="state" :label="EXECUTION_STATE_LABEL[state]" size="sm" /></dd></div>
      <div><dt>退出码</dt><dd data-testid="sandbox-exit-code">{{ exitCode ?? '—' }}</dd></div>
      <div><dt>命令</dt><dd><code>{{ current.shell ? `bash -lc ${current.shell}` : (current.argv ?? []).join(' ') }}</code></dd></div>
      <div><dt>工作目录</dt><dd><code>{{ current.cwd }}</code></dd></div>
      <div><dt>时限</dt><dd>{{ formatSeconds(current.timeoutSeconds) }}</dd></div>
      <div v-if="current.startedAt"><dt>开始</dt><dd>{{ formatTimestamp(current.startedAt) }}</dd></div>
      <div v-if="current.finishedAt"><dt>结束</dt><dd>{{ formatTimestamp(current.finishedAt) }}</dd></div>
      <div v-if="cancelReason"><dt>取消原因</dt><dd>{{ CANCEL_REASON_LABEL[cancelReason] ?? cancelReason }}</dd></div>
      <div v-if="diagnosticCode"><dt>诊断码</dt><dd><code>{{ diagnosticCode }}</code></dd></div>
    </dl>

    <p class="stream-status" role="status" data-testid="sandbox-stream-status">{{ streamLabel }}</p>
    <DiagnosticBanner v-if="readDiagnostic" :diagnostic="readDiagnostic" @retry="refresh" />

    <div class="streams">
      <div class="stream">
        <h4>stdout</h4>
        <pre class="output" data-testid="sandbox-stdout">{{ stdoutText }}</pre>
        <p v-if="stdoutNote" class="stream-note">{{ stdoutNote }}</p>
      </div>
      <div class="stream">
        <h4>stderr</h4>
        <pre class="output output--stderr" data-testid="sandbox-stderr">{{ stderrText }}</pre>
        <p v-if="stderrNote" class="stream-note">{{ stderrNote }}</p>
      </div>
    </div>
    <button v-if="canResume" type="button" class="tonal-button small" @click="startStream">继续读取输出</button>
  </section>
</template>

<script setup lang="ts">
import { computed, onBeforeUnmount, ref, shallowRef } from 'vue'
import { cancelSandboxExecution, getSandboxExecution } from '@labweaver/client-sdk'
import type { CancelReason, ExecutionState, SandboxExecution } from '@labweaver/client-sdk'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import { diagnosticFromError, type DiagnosticViewModel } from '@/types/async'
import { ExecutionOutput } from '@/utils/executionOutput'
import { followExecution, type ExecutionStreamStatus } from '@/utils/executionStream'
import { formatBytes, formatTimestamp, idempotencyKey } from '@/utils/format'
import { EXECUTION_STATE_LABEL, executionFinished, formatSeconds } from '@/utils/sandbox'

const props = defineProps<{
  sandboxId: string
  execution: SandboxExecution
  writable: boolean
}>()

const emit = defineEmits<{ changed: [execution: SandboxExecution]; close: [] }>()

const CANCEL_REASON_LABEL: Record<CancelReason, string> = {
  session_deleted: '会话已删除',
  max_lifetime: '会话到达最长存活时间',
}

const STREAM_LABEL: Record<ExecutionStreamStatus, string> = {
  connecting: '正在连接输出流…',
  streaming: '正在接收输出。',
  reconnecting: '输出流已断开，正在从上次位置继续…',
  finished: '输出已完整接收。',
  released: '会话的磁盘已回收，输出不再可读。下方是平台保存的预览（每个流最多 64 KiB）。',
  denied: '无权读取这条执行的输出。',
  gap: '输出流缺少一段数据，下方显示的输出不完整。可下载日志文件核对，或刷新页面重新读取。',
  stopped: '已停止读取输出；命令仍在会话中运行。',
}

const current = shallowRef<SandboxExecution>(props.execution)
let output = new ExecutionOutput()
const revision = ref(0)
const streamStatus = ref<ExecutionStreamStatus | null>(null)
const readDiagnostic = ref<DiagnosticViewModel | null>(null)
const cancelling = ref(false)
let abort: AbortController | null = null

const state = computed<ExecutionState>(() => {
  void revision.value
  return output.state ?? current.value.state
})
const finished = computed(() => executionFinished(state.value))
const exitCode = computed(() => {
  void revision.value
  return output.state ? output.exitCode : current.value.exitCode ?? null
})
const cancelReason = computed(() => {
  void revision.value
  return output.cancelReason ?? current.value.cancelReason ?? null
})
const diagnosticCode = computed(() => {
  void revision.value
  return output.diagnosticCode ?? current.value.diagnosticCode ?? null
})

/** The stream once it delivered bytes; otherwise the preview the execution record carries. */
const usePreview = computed(() => {
  void revision.value
  return output.stdout.length === 0 && output.stderr.length === 0
})
const stdoutText = computed(() => {
  void revision.value
  return usePreview.value ? current.value.stdout.text : output.stdout.text
})
const stderrText = computed(() => {
  void revision.value
  return usePreview.value ? current.value.stderr.text : output.stderr.text
})

function note(preview: SandboxExecution['stdout'], hidden: number, total: number): string {
  if (usePreview.value) return preview.truncated ? `预览只显示前 64 KiB，完整输出共 ${formatBytes(preview.nextOffset)}。` : ''
  return hidden > 0 ? `页面只显示前 ${formatBytes(total - hidden)}，其余 ${formatBytes(hidden)} 未显示。` : ''
}
const stdoutNote = computed(() => {
  void revision.value
  return note(current.value.stdout, output.stdout.hiddenBytes, output.stdout.length)
})
const stderrNote = computed(() => {
  void revision.value
  return note(current.value.stderr, output.stderr.hiddenBytes, output.stderr.length)
})

const streamLabel = computed(() => {
  if (!current.value.outputAvailable) return '会话的磁盘已回收，输出不再可读。下方是平台保存的预览。'
  if (state.value === 'queued') return '命令排队中，开始运行后显示输出。'
  return streamStatus.value ? STREAM_LABEL[streamStatus.value] : ''
})

const canResume = computed(() => current.value.outputAvailable && (streamStatus.value === 'stopped' || streamStatus.value === 'gap'))

async function refresh() {
  readDiagnostic.value = null
  const result = await getSandboxExecution({ path: { id: props.sandboxId, executionId: props.execution.executionId } })
  if (result.error) {
    readDiagnostic.value = diagnosticFromError(result.error, 'SANDBOX_EXECUTION_READ_FAILED', '读取执行状态失败。')
    return
  }
  current.value = result.data
  emit('changed', result.data)
}

function startStream() {
  abort?.abort()
  if (!current.value.outputAvailable) return
  if (output.gap) {
    // Start over from the beginning of the persisted log instead of guessing the missing bytes.
    output = new ExecutionOutput()
    revision.value += 1
  }
  abort = new AbortController()
  const signal = abort.signal
  void followExecution({
    sandboxId: props.sandboxId,
    executionId: props.execution.executionId,
    output,
    signal,
    onStatus: (status) => {
      if (!signal.aborted || status === 'stopped') streamStatus.value = status
    },
    onOutput: () => { revision.value += 1 },
  }).then((status) => {
    if (status === 'finished' || status === 'released') void refresh()
  })
}

async function cancel() {
  if (cancelling.value) return
  cancelling.value = true
  readDiagnostic.value = null
  try {
    const result = await cancelSandboxExecution({
      path: { id: props.sandboxId, executionId: props.execution.executionId },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: {},
    })
    if (result.error) {
      readDiagnostic.value = diagnosticFromError(result.error, 'SANDBOX_EXECUTION_CANCEL_FAILED', '取消失败。')
      return
    }
    current.value = result.data
    emit('changed', result.data)
  } finally {
    cancelling.value = false
  }
}

/** A queued execution has no output yet: read its state until it starts, then follow its events. */
let queuedTimer: ReturnType<typeof setTimeout> | undefined
async function waitForStart() {
  await refresh()
  if (current.value.state === 'queued') {
    queuedTimer = setTimeout(() => { void waitForStart() }, 3_000)
    return
  }
  startStream()
}

if (current.value.state === 'queued') void waitForStart()
else if (current.value.outputAvailable) startStream()

onBeforeUnmount(() => {
  clearTimeout(queuedTimer)
  abort?.abort()
})
</script>

<style scoped>
.execution-detail {
  display: grid;
  gap: var(--space-3);
  padding: var(--space-4);
}

.detail-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-2);
}

.detail-header h3 {
  font: var(--md-sys-title-small);
}

.detail-actions {
  display: flex;
  gap: var(--space-2);
}

.facts {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
  gap: var(--space-2) var(--space-4);
  font: var(--md-sys-body-small);
}

.facts dt,
.stream-status,
.stream-note {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}

.streams {
  display: grid;
  gap: var(--space-3);
}

.stream h4 {
  font: var(--md-sys-label-large);
  margin-bottom: var(--space-1);
}

.output {
  max-height: 360px;
  min-height: 48px;
  overflow: auto;
  padding: var(--space-3);
  border-radius: var(--md-sys-shape-small);
  background: #1e1e1e;
  color: #d4d4d4;
  font-size: 12px;
  white-space: pre-wrap;
  word-break: break-all;
}

.output--stderr {
  color: #f48771;
}
</style>
