<template>
  <section class="executions-panel" aria-labelledby="sandbox-exec-title">
    <h2 id="sandbox-exec-title">{{ writable ? '运行命令' : '命令执行' }}</h2>
    <form v-if="writable" class="run-form" @submit.prevent="submit">
      <fieldset class="mode">
        <legend class="field-label">方式</legend>
        <label><input v-model="mode" type="radio" value="argv" /> 参数列表（argv，不经过 Shell）</label>
        <label><input v-model="mode" type="radio" value="shell" /> Shell（/bin/bash -lc）</label>
      </fieldset>
      <label v-if="mode === 'argv'" class="field">
        <span class="field-label">参数，每行一个</span>
        <textarea v-model="argvText" class="text-input mono" rows="3" placeholder="python&#10;analyze.py" spellcheck="false" data-testid="sandbox-argv" />
      </label>
      <label v-else class="field">
        <span class="field-label">Shell 命令</span>
        <textarea v-model="shellText" class="text-input mono" rows="3" placeholder="python analyze.py | tee log.txt" spellcheck="false" data-testid="sandbox-shell" />
      </label>
      <div class="inline-fields">
        <label class="field">
          <span class="field-label">工作目录</span>
          <input v-model.trim="cwd" class="text-input mono" />
        </label>
        <label class="field">
          <span class="field-label">时限（秒，上限 {{ maxTimeoutSeconds }}）</span>
          <input v-model.trim="timeoutText" class="text-input" inputmode="numeric" />
        </label>
      </div>
      <p v-if="formError" class="form-error" role="alert">{{ formError }}</p>
      <div class="form-actions">
        <button type="submit" class="filled-button" :disabled="!writable || submitting" data-testid="sandbox-run">
          {{ submitting ? '提交中…' : '运行' }}
        </button>
        <span class="form-note">同一会话一次只运行一条命令，其余排队。命令在会话中独立运行，关闭页面不会停止它。</span>
      </div>
      <DiagnosticBanner v-if="submitDiagnostic" :diagnostic="submitDiagnostic" />
    </form>
    <div class="list-header">
      <h3>执行记录</h3>
      <button type="button" class="text-button small" :disabled="executions.kind === 'loading'" @click="load">刷新</button>
    </div>
    <AsyncStateView :state="executions" empty-text="还没有执行记录。" @retry="load">
      <template #success="{ data }">
        <DataTable :columns="columns" :rows="data" aria-label="执行记录" interactive @row-click="select">
          <template #executionId="{ row }"><code>{{ shortId(row.executionId) }}</code></template>
          <template #command="{ row }"><code class="command">{{ commandText(row) }}</code></template>
          <template #state="{ row }">
            <GcpStatusPill :state="row.state" :label="EXECUTION_STATE_LABEL[row.state as ExecutionState]" size="sm" />
          </template>
          <template #exitCode="{ row }">{{ row.exitCode ?? '—' }}</template>
          <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
        </DataTable>
        <div v-if="nextCursor" class="load-more">
          <button type="button" class="outlined-button small" @click="loadMore">加载更多</button>
        </div>
      </template>
    </AsyncStateView>
    <SandboxExecutionDetail
      v-if="selected"
      :key="selected.executionId"
      :sandbox-id="sandboxId"
      :execution="selected"
      :writable="writable"
      @changed="onExecutionChanged"
      @finished="finish"
      @close="selected = null"
    />
  </section>
</template>
<script setup lang="ts">
import { computed, onBeforeUnmount, ref, shallowReactive, shallowRef, watch } from 'vue'
import { executeSandbox, getSandboxExecution, listSandboxExecutions } from '@labweaver/client-sdk'
import type { ExecutionState, SandboxExecution } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import SandboxExecutionDetail from '@/components/sandbox/SandboxExecutionDetail.vue'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { readCursorPage } from '@/utils/cursorPagination'
import { formatTimestamp, shortId } from '@/utils/format'
import { EXECUTION_STATE_LABEL, executionFinished } from '@/utils/sandbox'
import { prepareSandboxExecution, settleSandboxExecution } from '@/utils/sandboxCommands'
const props = defineProps<{
  sandboxId: string
  actorId: string
  writable: boolean
  maxTimeoutSeconds: number
}>()
const emit = defineEmits<{ activity: []; finished: [] }>()
const mode = ref<'argv' | 'shell'>('argv')
const argvText = ref('')
const shellText = ref('')
const cwd = ref('/workspace')
const timeoutText = ref('120')
const formError = ref('')
const submitting = ref(false)
const submitDiagnostic = ref<DiagnosticViewModel | null>(null)
const executions = ref<AsyncState<SandboxExecution[]>>({ kind: 'idle' })
const nextCursor = ref<string | null>(null)
const selected = shallowRef<SandboxExecution | null>(null)
// Only executions seen live (or just submitted) can invalidate the directory.
// A stale list response must not re-arm an execution already finished by SSE.
const tracked = shallowReactive(new Map<string, 'active' | 'finished'>())
function finish(id: string) {
  if (tracked.get(id) !== 'active') return
  tracked.set(id, 'finished')
  emit('finished')
}
function observe(execution: SandboxExecution) {
  const id = execution.executionId
  if (executionFinished(execution.state)) finish(id)
  else if (!tracked.has(id)) tracked.set(id, 'active')
}
let seen = new Set<string>()
let generation = 0
const columns: DataTableColumn[] = [
  { key: 'executionId', title: '执行' },
  { key: 'command', title: '命令', truncate: true },
  { key: 'state', title: '状态' },
  { key: 'exitCode', title: '退出码', align: 'end' },
  { key: 'createdAt', title: '提交时间' },
]
const timeoutSeconds = computed(() => Number(timeoutText.value))
function commandText(execution: SandboxExecution): string {
  if (execution.shell) return `bash -lc ${execution.shell}`
  return (execution.argv ?? []).join(' ')
}
async function load() {
  const current = ++generation
  seen = new Set<string>()
  executions.value = { kind: 'loading', message: '加载执行记录…' }
  try {
    const page = await readCursorPage((cursor) => listSandboxExecutions({ path: { id: props.sandboxId }, query: { limit: 50, ...(cursor ? { cursor } : {}) } }), undefined, seen)
    if (current !== generation) return
    page.items.forEach(observe)
    nextCursor.value = page.nextCursor
    executions.value = page.items.length > 0 ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    if (current !== generation) return
    executions.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'SANDBOX_EXECUTIONS_LIST_FAILED', '加载执行记录失败。') }
  }
}
async function loadMore() {
  const cursor = nextCursor.value
  const loaded = executions.value
  if (!cursor || loaded.kind !== 'success') return
  const current = generation
  try {
    const page = await readCursorPage((next) => listSandboxExecutions({ path: { id: props.sandboxId }, query: { limit: 50, ...(next ? { cursor: next } : {}) } }), cursor, seen)
    if (current !== generation) return
    page.items.forEach(observe)
    nextCursor.value = page.nextCursor
    executions.value = { kind: 'success', data: [...loaded.data, ...page.items] }
  } catch (error) {
    if (current === generation) submitDiagnostic.value = diagnosticFromError(error, 'SANDBOX_EXECUTIONS_LIST_MORE_FAILED', '加载更多执行记录失败。')
  }
}
function select(execution: SandboxExecution) {
  selected.value = execution
}
function onExecutionChanged(execution: SandboxExecution) {
  observe(execution)
  if (executions.value.kind === 'success') {
    const rows = executions.value.data
    const index = rows.findIndex((item) => item.executionId === execution.executionId)
    if (index !== -1) rows[index] = execution
  }
}
// The selected execution already has a stream. If its detail is closed or
// switched, check one outstanding command at a time, only while visible.
const backgroundId = computed(() => {
  for (const [id, state] of tracked) {
    if (state === 'active' && id !== selected.value?.executionId) return id
  }
  return null
})
useVisiblePolling(async () => {
  const executionId = backgroundId.value
  if (!executionId) return
  const id = props.sandboxId
  const result = await getSandboxExecution({ path: { id, executionId } })
  if (id !== props.sandboxId || tracked.get(executionId) !== 'active') return
  if (!result.error) onExecutionChanged(result.data)
  else if (result.error.retryable === false) {
    tracked.delete(executionId)
    submitDiagnostic.value = diagnosticFromError(result.error, 'SANDBOX_EXECUTION_READ_FAILED', '读取执行状态失败。')
  }
}, computed(() => Boolean(backgroundId.value)), 3_000, 15_000)
async function submit() {
  formError.value = ''
  submitDiagnostic.value = null
  if (!props.writable || submitting.value) return
  const argv = argvText.value.split('\n').map((line) => line.trim()).filter(Boolean)
  const shell = shellText.value.trim()
  if (mode.value === 'argv' && argv.length === 0) {
    formError.value = '请至少填写一个参数。'
    return
  }
  if (mode.value === 'shell' && !shell) {
    formError.value = '请填写 Shell 命令。'
    return
  }
  if (cwd.value !== '/workspace' && !cwd.value.startsWith('/workspace/')) {
    formError.value = '工作目录必须位于 /workspace 内。'
    return
  }
  if (!Number.isInteger(timeoutSeconds.value) || timeoutSeconds.value <= 0 || timeoutSeconds.value > props.maxTimeoutSeconds) {
    formError.value = `时限必须是 1 到 ${props.maxTimeoutSeconds} 之间的整数秒。`
    return
  }
  const command = prepareSandboxExecution(props.actorId, props.sandboxId, {
    ...(mode.value === 'argv' ? { argv } : { shell }),
    cwd: cwd.value,
    timeoutSeconds: timeoutSeconds.value,
  })
  submitting.value = true
  try {
    const result = await executeSandbox({
      path: { id: props.sandboxId },
      headers: { 'Idempotency-Key': command.idempotencyKey },
      body: command.body,
    })
    settleSandboxExecution(props.actorId, props.sandboxId, command.idempotencyKey, result.error)
    if (result.error) {
      submitDiagnostic.value = diagnosticFromError(result.error, 'SANDBOX_EXECUTE_FAILED', '提交命令失败。')
      return
    }
    emit('activity')
    selected.value = result.data
    const id = result.data.executionId
    if (!tracked.has(id)) tracked.set(id, 'active')
    observe(result.data)
    await load()
  } finally {
    submitting.value = false
  }
}
watch(() => props.sandboxId, () => {
  selected.value = null
  tracked.clear()
  void load()
}, { immediate: true })
onBeforeUnmount(() => {
  generation++
  tracked.clear()
})
</script>
<style scoped>
.executions-panel { display: grid; gap: var(--space-4); }
.executions-panel h2, .list-header h3 { font: var(--md-sys-title-medium); }
.run-form { display: grid; gap: var(--space-3); max-width: 760px; }
.mode {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-4);
  border: none;
}
.mode legend { margin-bottom: var(--space-1); }
.field { display: grid; gap: var(--space-1); }
.field-label { font: var(--md-sys-label-large); }
.inline-fields { display: grid; grid-template-columns: 2fr 1fr; gap: var(--space-3); }
.mono, .command { font-family: var(--md-sys-font-family-mono); }
.form-error { color: var(--md-sys-color-error); }
.form-actions, .list-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-3);
}
.list-header { justify-content: space-between; }
.form-note { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.load-more { display: flex; justify-content: center; margin-top: var(--space-2); }
</style>
