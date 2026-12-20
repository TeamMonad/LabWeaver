<template>
  <div
    v-if="localAllowed"
    class="local-pi"
  >
    <h3>在自己的电脑上使用 pi（推荐）</h3>
    <p>
      自带模型密钥（BYOK）只在本机原生 pi 的私有配置中设置。使用 qengine · qwen4-35b-a3b，不把模型密钥交给工作区。
    </p>
    <div class="pi-actions">
      <button
        v-if="portalOrigin"
        type="button"
        class="filled-button small"
        data-testid="pi-download-config"
        @click="downloadConfig"
      >
        下载 workspace.json
      </button>
      <span
        v-else
        class="hint"
      >请从 HTTPS 门户下载配置。</span>
      <a
        href="/help/research#workspace-pi"
        target="_blank"
        rel="noopener"
      >本机配置步骤</a>
      <a
        href="/downloads"
        target="_blank"
        rel="noopener"
      >CLI 下载</a>
    </div>
    <p class="hint">
      能做：查已绑定工作区的资源与状态、提交批量任务，提交前先核对项目和工作区。
      不能做：平台扩展不能直接读取远程工作区文件，也不能替你操作容器终端——交互命令请自己打开容器终端。
    </p>
    <details class="local-pi-details">
      <summary>本机配置与安全说明</summary>
      <ol class="local-pi-steps hint">
        <li>下载 <code>workspace.json</code> 保存到本机私有目录，它不含凭据。</li>
        <li>把个人访问令牌单独存入本机文件并设 <code>0600</code>，<code>tokenFile</code> 只填该文件的绝对路径。</li>
        <li>运行 <code>lw pi --config /绝对路径/workspace.json</code>，先列资源核对后再提交任务。</li>
      </ol>
      <p class="hint">
        安全：模型密钥只放本机原生 pi 私有配置，令牌不要粘贴到工作区、容器或对话。
        发布工件时在对话中说清资源和文件路径，内容不会读进对话；具体工具见手册。
      </p>
    </details>
  </div>
  <h3>浏览器托管会话</h3>
  <div class="pi-header">
    <p
      v-if="!writable"
      class="hint"
    >
      viewer 只能查看会话状态。连接和管理会话需要项目编辑权限。
    </p>
    <p
      v-else-if="!ready"
      class="hint"
    >
      工作区尚未就绪。请先启动工作区或排除工作区故障，再使用 pi。
    </p>
    <p
      v-else-if="workspaceBusy"
      class="hint"
    >
      工作区操作进行中，请等操作完成后再使用 pi。
    </p>
    <p
      v-else
      class="hint"
    >
      项目编辑者可共享会话。连接终端不代表已获得模型授权，只有单独授权后才能调用模型。
      <strong>不要在此粘贴密钥或令牌，原生 pi 的 <code>/login</code> 可能回显输入。</strong>
    </p>
    <div class="pi-actions">
      <button
        ref="refreshButton"
        type="button"
        class="text-button small"
        :disabled="busy"
        @click="load()"
      >
        刷新会话
      </button>
      <button
        v-if="writable"
        type="button"
        class="outlined-button small"
        :disabled="!canAct || busy"
        data-testid="pi-create"
        @click="submit({ action: 'create' })"
      >
        新建交互会话
      </button>
    </div>
  </div>
  <OperationTracker
    v-if="operation"
    :status-url="operation.statusUrl"
    :label="actionLabels[operation.action]"
    @done="onDone"
  />
  <p
    v-else-if="request || notice"
    role="status"
  >
    {{ request || notice }}
  </p>
  <DiagnosticBanner
    v-if="failure"
    :diagnostic="failure"
    :retryable="!!retryRead && !busy"
    @retry="retryRead?.()"
  />
  <div
    v-if="failedOperation && canAct"
    class="pi-actions"
  >
    <button
      type="button"
      class="outlined-button small"
      :disabled="busy"
      @click="submit({ action: 'retry', previous: failedOperation })"
    >
      重试失败步骤
    </button>
    <span class="hint">修复问题后重试原操作，无需新建会话。</span>
  </div>
  <div
    v-if="terminal && canAct"
    class="pi-terminal"
  >
    <div class="pi-header">
      <h3>交互会话 · {{ shortId(terminal.id) }}</h3>
      <button
        ref="disconnectButton"
        type="button"
        class="outlined-button small"
        @click="disconnect"
      >
        断开连接
      </button>
    </div>
    <p class="hint">
      断开不会停止任务。<code>/workspace</code> 由项目共享。请勿在终端、模板或共享目录中填写密钥。
    </p>
    <WorkspaceTerminal
      :key="terminal.terminalId"
      :pi-terminal-id="terminal.terminalId"
      @reconnect="inspect(terminal.id, true)"
    />
  </div>
  <DataTable
    v-if="sessions"
    :rows="sessions"
    :columns="columns"
    aria-label="原生 pi 会话"
    empty-text="还没有 pi 会话。"
  >
    <template #id="{ row }">
      <span>{{ row.mode === 'interactive' ? '交互' : 'RPC' }}</span>
      <code class="session-id">{{ row.id }}</code>
    </template>
    <template #status="{ row }">
      <GcpStatusPill
        :state="row.status"
        :label="labels[row.status]"
        size="sm"
      />
    </template>
    <template #createdAt="{ row }">
      {{ formatTimestamp(row.createdAt) }}
    </template>
    <template #actions="{ row }">
      <div class="pi-actions">
        <button
          type="button"
          class="text-button small"
          :aria-label="`查看状态 ${row.id}`"
          :disabled="busy"
          @click="inspect(row.id)"
        >
          查看状态
        </button>
        <span
          v-if="row.mode === 'rpc'"
          class="hint"
        >RPC 不提供交互终端</span>
        <template v-else-if="canAct && row.mode === 'interactive'">
          <template v-if="row.status === 'running'">
            <button
              v-if="terminal?.id !== row.id"
              type="button"
              class="tonal-button small"
              :aria-label="`${row.id === lastTerminal ? '重新连接' : '连接'} ${row.id}`"
              :disabled="busy"
              @click="inspect(row.id, true)"
            >
              {{ row.id === lastTerminal ? '重新连接' : '连接' }}
            </button>
            <button
              type="button"
              class="text-button small danger-button"
              :aria-label="`停止会话 ${row.id}`"
              :disabled="busy"
              @click="stopId = row.id"
            >
              停止会话
            </button>
          </template>
          <button
            v-else-if="resumable.has(row.status) && failedOperation?.id !== row.id"
            type="button"
            class="tonal-button small"
            :aria-label="`恢复会话 ${row.id}`"
            :disabled="busy"
            @click="submit({ action: 'resume', id: row.id })"
          >
            恢复会话
          </button>
        </template>
      </div>
    </template>
  </DataTable>
  <FormDialog
    v-if="stopId && canAct"
    open
    title="停止 pi 会话？"
    @close="stopId = null"
  >
    <p>停止会话 <code>{{ stopId }}</code> 会中断它正在运行的工具，影响所有连接者。之后可恢复会话，但不会继续已中断的任务。</p>
    <template #actions>
      <button
        type="button"
        class="text-button"
        @click="stopId = null"
      >
        取消
      </button>
      <button
        type="button"
        class="filled-button danger-button"
        :disabled="busy"
        @click="submit({ action: 'stop', id: stopId })"
      >
        确认停止
      </button>
    </template>
  </FormDialog>
</template>
<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import {
  createWorkspacePiSession, deletePiSession, getPiSession, listWorkspacePiSessions, resumePiSession, retryWorkspaceOperation,
  type WorkspaceOperation, type WorkspacePiSession,
} from '@labweaver/client-sdk'
import DataTable from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import OperationTracker from '@/components/common/OperationTracker.vue'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { extractProblemDetails, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { collectCursorPages } from '@/utils/cursorPagination'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { downloadBlob } from '@/utils/sandbox'
import { parseStatusUrl, type StatusSnapshot } from '@/utils/statusUrl'
import WorkspaceTerminal from './WorkspaceTerminal.vue'

const props = defineProps<{ workspaceId: string; projectId: string; writable: boolean; ready: boolean; workspaceBusy: boolean }>()
const portalOrigin = typeof window !== 'undefined' && window.location.protocol === 'https:' ? window.location.origin : null
const accessDenied = ref(false)
const localAllowed = computed(() => props.writable && props.ready && !props.workspaceBusy && !accessDenied.value)
function downloadConfig() {
  if (!portalOrigin || !localAllowed.value) return
  const config = { baseUrl: portalOrigin, projectId: props.projectId, workspaceId: props.workspaceId, tokenFile: '' }
  downloadBlob(new Blob([JSON.stringify(config, null, 2)], { type: 'application/json' }), 'workspace.json')
}
const columns = [
  { key: 'id', title: '会话' }, { key: 'status', title: '状态' },
  { key: 'createdAt', title: '创建时间' }, { key: 'actions', title: '操作' },
]
const labels: Record<string, string> = {
  creating: '创建中', running: '运行中', stopping: '停止中', stopped: '已停止', exited: '已退出',
  interrupted: '已中断', protocol_failed: '协议错误', failed: '失败', deleted: '已删除',
}
const resumable = new Set(['stopped', 'exited', 'interrupted', 'protocol_failed', 'failed'])
const actionLabels = { create: '创建 pi 会话', stop: '停止 pi 会话', resume: '恢复 pi 会话' }
interface Operation {
  action: keyof typeof actionLabels
  id: string
  operationId: string
  statusUrl: string
}
type Command = { action: 'create' } | { action: 'stop' | 'resume'; id: string } | { action: 'retry'; previous: Operation }
const sessions = ref<WorkspacePiSession[] | null>(null)
const request = ref('')
const notice = ref('')
const operation = shallowRef<Operation | null>(null)
const failedOperation = shallowRef<Operation | null>(null)
const failure = shallowRef<DiagnosticViewModel | null>(null)
const retryRead = shallowRef<(() => void) | null>(null)
const stopId = ref<string | null>(null)
const terminal = shallowRef<{ id: string; terminalId: string } | null>(null)
const lastTerminal = ref('')
const refreshButton = ref<HTMLButtonElement>()
const disconnectButton = ref<HTMLButtonElement>()
const canAct = computed(() => localAllowed.value && !!sessions.value)
const busy = computed(() => !!request.value || !!operation.value)
const transitional = computed(() => !busy.value && !failure.value && !stopId.value
  && !!sessions.value?.some(({ status }) => status === 'creating' || status === 'stopping'))
let pending: { target: string; key: string } | undefined
let generation = 0
const lifetime = new AbortController()
onBeforeUnmount(() => {
  lifetime.abort()
  sessions.value = null
})
watch(canAct, (allowed) => {
  if (!allowed) {
    terminal.value = null
    stopId.value = null
  }
})
function disconnect() {
  terminal.value = null
  notice.value = '已断开连接，未停止 pi 会话。'
  refreshButton.value?.focus()
}
function clearFeedback() {
  failure.value = null
  retryRead.value = null
  notice.value = ''
}
function report(cause: unknown, message: string, retry?: () => void) {
  // Do not echo runtime output or credential-related details into the copyable banner.
  const problem = extractProblemDetails(cause)
  if (problem?.status === 401 || problem?.status === 403) {
    accessDenied.value = true
    sessions.value = null
    terminal.value = null
  }
  failure.value = makeDiagnostic(problem?.diagnosticCode ?? 'WORKSPACE_PI_FAILED', message, !!retry, problem)
  retryRead.value = retry ?? null
}
async function load(quiet = false) {
  if (busy.value) return
  const current = ++generation
  if (!quiet) {
    clearFeedback()
    request.value = '正在读取 pi 会话…'
  }
  try {
    const { items } = await collectCursorPages((cursor) => listWorkspacePiSessions({
      path: { id: props.workspaceId }, query: { limit: 200, ...(cursor ? { cursor } : {}) }, signal: lifetime.signal,
    }))
    if (lifetime.signal.aborted || current !== generation) return
    if (items.some((item) => item.workspaceId !== props.workspaceId)) {
      report(null, '会话列表与当前工作区不匹配，未加载。请重新选择工作区。')
      return
    }
    accessDenied.value = false
    sessions.value = items
    if (terminal.value && !sessions.value.some((item) => item.id === terminal.value?.id && item.status === 'running')) terminal.value = null
  } catch (cause) {
    if (!lifetime.signal.aborted && current === generation && !failure.value) report(cause, '无法读取 pi 会话列表。', () => load())
  } finally {
    if (!quiet) request.value = ''
  }
}
useVisiblePolling(() => load(true), transitional, 5_000, 15_000)
void load()

// List rows can be stale. Only a fresh, matching interactive session may supply a terminal.
async function inspect(id: string, connect = false) {
  if (busy.value || (connect && !canAct.value)) return
  generation += 1
  clearFeedback()
  if (connect) terminal.value = null
  request.value = '正在确认 pi 会话状态…'
  try {
    const result = await getPiSession({ path: { id } })
    if (lifetime.signal.aborted) return
    if (result.error) throw result.error
    const session = result.data
    if (session.id !== id || session.workspaceId !== props.workspaceId) {
      report(null, '返回的会话与当前工作区或所选会话不匹配，未连接。请刷新会话。')
      return
    }
    if (!sessions.value) return
    const index = sessions.value.findIndex((item) => item.id === id)
    if (index < 0) sessions.value.unshift(session)
    else sessions.value[index] = session
    const running = session.mode === 'interactive' && session.status === 'running'
    if (terminal.value?.id === id && (!running || terminal.value.terminalId !== session.terminalId)) terminal.value = null
    notice.value = `会话 ${shortId(id)}：${labels[session.status] ?? session.status}。`
    if (!connect || !canAct.value) return
    if (!running || !session.terminalId) {
      report(null, '原生 pi 交互终端暂不可用。请查看状态；若会话已停止，请先恢复会话。', () => inspect(id, true))
      return
    }
    terminal.value = { id, terminalId: session.terminalId }
    lastTerminal.value = id
    await nextTick()
    disconnectButton.value?.focus()
  } catch (cause) {
    if (terminal.value?.id === id) terminal.value = null
    report(cause, '读取 pi 会话状态失败，请重试或刷新会话。', () => sessions.value ? inspect(id, connect) : load())
  } finally {
    request.value = ''
  }
}

async function submit(command: Command) {
  if (busy.value || !canAct.value) return
  generation += 1
  clearFeedback()
  stopId.value = null
  const action = command.action === 'retry' ? command.previous.action : command.action
  const id = command.action === 'create' ? props.workspaceId : command.action === 'retry' ? command.previous.operationId : command.id
  const target = `${command.action}:${id}`
  if (pending?.target !== target) pending = { target, key: idempotencyKey() }
  const options = { path: { id }, headers: { 'Idempotency-Key': pending.key } }
  request.value = `正在提交${actionLabels[action]}请求…`
  try {
    const result = await (command.action === 'create'
      ? createWorkspacePiSession({ ...options, body: { mode: 'interactive' } })
      : command.action === 'stop' ? deletePiSession(options)
        : command.action === 'resume' ? resumePiSession(options) : retryWorkspaceOperation(options))
    if (lifetime.signal.aborted) return
    if (result.error) throw result.error
    pending = undefined
    const { operationId, workspaceId, piSessionId, statusUrl } = result.data
    const sessionId = command.action === 'create' ? piSessionId : command.action === 'retry' ? command.previous.id : command.id
    const location = parseStatusUrl(statusUrl)
    if (!sessionId || workspaceId !== props.workspaceId || location?.kind !== 'workspace-operation' || location.id !== operationId) {
      report(null, '操作已受理，但无法核对会话或进度地址。请刷新会话，勿重复创建。', () => load())
      return
    }
    if (action === 'stop' && terminal.value?.id === sessionId) terminal.value = null
    failedOperation.value = null
    operation.value = { action, id: sessionId, operationId, statusUrl }
  } catch (cause) {
    report(cause, `${actionLabels[action]}请求未确认。请刷新会话核对状态，再决定是否重试。`)
  } finally {
    request.value = ''
  }
}
function onDone(snapshot: StatusSnapshot) {
  const current = operation.value
  operation.value = null
  if (!current) return
  const result = snapshot.result as WorkspaceOperation
  if (result.operationId !== current.operationId || result.workspaceId !== props.workspaceId) {
    report(null, '操作结果与当前工作区不匹配，未连接。请刷新会话。')
    return
  }
  if (!snapshot.succeeded) {
    if (snapshot.status === 'failed') failedOperation.value = current
    const failed = result.results.find((step) => step.status === 'failed')
    report(failed?.diagnostic, `${actionLabels[current.action]}未完成。请检查工作区、项目配额和 Agent 运行环境。`)
    void load(true)
    return
  }
  void inspect(current.id, current.action !== 'stop' && canAct.value)
}
</script>
<style scoped>
.pi-header, .pi-actions { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
.pi-header { justify-content: space-between; }
h3 { font: var(--md-sys-title-small); }
.local-pi { display: grid; gap: var(--space-2); padding-block-end: var(--space-3); border-bottom: 1px solid var(--md-sys-color-outline-variant); overflow-wrap: anywhere; }
.hint, .session-id { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.local-pi-details summary { width: fit-content; cursor: pointer; color: var(--md-sys-color-primary); font: var(--md-sys-body-small); }
.local-pi-steps { margin-block: var(--space-2) 0; padding-inline-start: var(--space-4); display: grid; gap: var(--space-1); }
.session-id { display: block; font-family: var(--md-sys-font-family-mono); overflow-wrap: anywhere; }
.pi-terminal { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--space-2); }
</style>
