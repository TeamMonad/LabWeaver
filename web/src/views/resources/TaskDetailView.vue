<template>
  <div class="task-detail-view">
    <RouterLink class="back" :to="{ path: '/resources/tasks', query: { projectId: projects.selectedProjectId } }">← 返回任务列表</RouterLink>
    <AsyncStateView :state="task" @retry="load">
      <template #success="{ data }">
        <header class="detail-header">
          <div>
            <h1>任务 <code>{{ shortId(data.resourceId) }}</code></h1>
            <p class="subtitle"><GcpStatusPill :state="data.status" :label="taskStateLabel(data)" size="sm" data-testid="task-phase" /></p>
          </div>
          <div v-if="(operable && cancellable(data)) || (mutable && (taskDeletable(data) || deleteRetryable(data, operation?.deleteOf)))" class="actions">
            <button v-if="operable && cancellable(data)" type="button" class="outlined-button small danger-button" :disabled="busy || Boolean(operation)" data-testid="task-cancel" @click="confirmCancel = true">取消任务</button>
            <button v-if="mutable && taskDeletable(data)" type="button" class="outlined-button small danger-button" :disabled="busy || Boolean(operation)" data-testid="task-delete" @click="confirmDelete = true">删除任务</button>
            <button v-if="mutable && deleteRetryable(data, operation?.deleteOf)" type="button" class="outlined-button small danger-button" :disabled="busy || Boolean(operation)" data-testid="task-delete-retry" @click="runDelete">重试删除</button>
          </div>
        </header>
        <OperationTracker v-if="operation" :status-url="operation.statusUrl" :label="operation.label" @done="onDone" />
        <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" />

        <section class="md-card section-card" aria-label="概况">
          <dl class="facts">
            <div><dt>资源 ID</dt><dd><code>{{ data.resourceId }}</code></dd></div>
            <div><dt>类型</dt><dd>{{ taskClassLabel(data) }}</dd></div>
            <div><dt>阶段</dt><dd>{{ taskPhaseLabel(data.observation?.phase) }}</dd></div>
            <div v-if="data.observation?.phase === 'queued'" data-testid="task-reason"><dt>排队原因</dt><dd>{{ taskQueueReasonLabel(data.observation.reason, data.observation.message) }}</dd></div>
            <div v-if="outcome" data-testid="task-outcome"><dt>说明</dt><dd>{{ outcome }}</dd></div>
            <div v-if="rawObservation" data-testid="task-raw">
              <dt>诊断信息</dt>
              <dd><details><summary>平台记录的原文</summary><code class="raw">{{ rawObservation }}</code></details></dd>
            </div>
            <div><dt>节点</dt><dd>{{ data.observation?.nodeName ?? '—' }}</dd></div>
            <div><dt>规格</dt><dd>{{ spec ? `${spec.cpu} CPU · ${spec.memory} · 时限 ${spec.timeoutSeconds} 秒` : '—' }}</dd></div>
            <div><dt>节点分组</dt><dd>{{ spec?.nodeGroup ?? '不限' }}</dd></div>
            <div><dt>出网策略</dt><dd><code>{{ spec?.egressPolicy ?? '—' }}</code></dd></div>
            <div v-if="spec?.argv?.length"><dt>命令</dt><dd><code>{{ spec.argv.join(' ') }}</code></dd></div>
            <div v-if="spec?.imageName"><dt>构建镜像名</dt><dd><code>{{ spec.imageName }}</code></dd></div>
            <div v-if="spec?.outputPaths?.length"><dt>输出路径</dt><dd><code>{{ spec.outputPaths.join(', ') }}</code></dd></div>
            <div v-if="data.diagnosticCode"><dt>诊断码</dt><dd><code>{{ data.diagnosticCode }}</code></dd></div>
          </dl>
        </section>

        <section class="md-card section-card" aria-labelledby="task-logs-title">
          <div class="section-header">
            <h2 id="task-logs-title">日志（最后 {{ LOG_TAIL_LINES }} 行）</h2>
            <button v-if="data.status !== 'deleted'" type="button" class="text-button small" :disabled="logsLoading" data-testid="task-logs-refresh" @click="loadLogs">刷新日志</button>
          </div>
          <p v-if="data.status === 'deleted'" class="hint" data-testid="task-logs-deleted">任务已删除，日志随之删除。</p>
          <DiagnosticBanner v-else-if="logsDiagnostic" :diagnostic="logsDiagnostic" />
          <pre v-else-if="logs !== null" class="logs" data-testid="task-logs">{{ logs || '（暂无输出）' }}</pre>
          <p v-else class="hint">加载日志…</p>
        </section>

        <section class="md-card section-card" aria-labelledby="task-artifacts-title">
          <div class="section-header">
            <h2 id="task-artifacts-title">产物</h2>
            <button type="button" class="text-button small" @click="loadArtifacts">刷新</button>
          </div>
          <p class="hint">任务成功结束后，输出路径中的文件发布为产物；镜像构建不产生产物。产物 ID 可以作为其他任务的输入。</p>
          <AsyncStateView :state="artifacts" empty-text="还没有产物。" @retry="loadArtifacts">
            <template #success="{ data: rows }">
              <DataTable :columns="artifactColumns" :rows="rows" aria-label="任务产物">
                <template #name="{ row }">{{ row.name }}</template>
                <template #artifactId="{ row }"><span class="row-actions"><code :title="row.artifactId">{{ shortId(row.artifactId) }}</code><CopyButton :text="row.artifactId" label="复制 ID" /></span></template>
                <template #size="{ row }">{{ formatBytes(row.size) }}</template>
                <template #expiresAt="{ row }">{{ formatTimestamp(row.expiresAt) }}{{ isExpired(row) ? '（已到期）' : '' }}</template>
                <template #actions="{ row }">
                  <span class="row-actions">
                    <button type="button" class="text-button small" :disabled="isExpired(row)" :data-testid="`task-artifact-download-${row.artifactId}`" @click="download(row)">下载</button>
                    <button v-if="mutable" type="button" class="text-button small error" :disabled="artifactDeleting" :data-testid="`task-artifact-delete-${row.artifactId}`" @click="pendingArtifactDelete = row">删除</button>
                  </span>
                </template>
              </DataTable>
              <div v-if="artifactCursor" class="load-more">
                <button type="button" class="outlined-button small" @click="loadMoreArtifacts">加载更多</button>
              </div>
            </template>
          </AsyncStateView>
          <DiagnosticBanner v-if="artifactDiagnostic" :diagnostic="artifactDiagnostic" />
        </section>
      </template>
    </AsyncStateView>

    <ConfirmDialog
      :open="confirmCancel"
      title="取消任务？"
      description="排队中的任务不会再被准入；运行中的任务会被终止，输出文件不会发布为产物。取消后不能恢复，需要时请重新提交。"
      confirm-text="取消任务"
      cancel-text="返回"
      severity="error"
      @confirm="runCancel"
      @cancel="confirmCancel = false"
    />
    <ConfirmDialog
      :open="confirmDelete"
      title="删除任务？"
      :description="TASK_DELETE_DESCRIPTION"
      confirm-text="删除任务"
      cancel-text="返回"
      severity="error"
      @confirm="runDelete"
      @cancel="confirmDelete = false"
    />
    <ConfirmDialog
      :open="pendingArtifactDelete !== null"
      :title="`删除产物 ${pendingArtifactDelete?.name ?? ''}？`"
      :description="ARTIFACT_DELETE_DESCRIPTION"
      confirm-text="删除"
      severity="error"
      @confirm="runArtifactDelete"
      @cancel="pendingArtifactDelete = null"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { RouterLink, useRoute } from 'vue-router'
import { deleteResource, downloadArtifact, getResource, getResourceLogs, listResourceArtifacts, stopResource } from '@labweaver/client-sdk'
import type { Artifact, Resource } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import CopyButton from '@/components/common/CopyButton.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import OperationTracker from '@/components/common/OperationTracker.vue'
import { useProjects } from '@/composables/useProjects'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { ARTIFACT_DELETE_DESCRIPTION, removeArtifact } from '@/utils/artifacts'
import { readCursorPage } from '@/utils/cursorPagination'
import { formatBytes, formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { canMutate, canOperate } from '@/utils/projectAccess'
import { deleteIncomplete, deleteRetryable } from '@/utils/resourceDelete'
import { taskCancellable, taskOutcomeLabel, taskPhaseLabel, taskQueueReasonLabel } from '@/utils/queues'
import { downloadBlob } from '@/utils/sandbox'
import type { StatusSnapshot } from '@/utils/statusUrl'
import { TASK_DELETE_DESCRIPTION, taskClassLabel, taskDeletable, taskDeleteFailure, taskSpecOf, taskStateLabel } from '@/utils/tasks'

const LOG_TAIL_LINES = 500

const route = useRoute()
const projects = useProjects()
/** Cancelling stops the task (Operate, organization administrators too); deleting the task or its artifacts is Mutate. */
const operable = computed(() => canOperate(projects.selectedProject?.effectiveRole))
const mutable = computed(() => canMutate(projects.selectedProject?.effectiveRole))
const resourceId = computed(() => String(route.params.resourceId ?? ''))
const task = ref<AsyncState<Resource>>({ kind: 'idle' })
const busy = ref(false)
const confirmCancel = ref(false)
const confirmDelete = ref(false)
/** The followed cancel or delete; `deleteOf` marks a delete so a stuck `deleting` task is not offered a second one meanwhile. */
const operation = ref<{ statusUrl: string; label: string; deleteOf?: string } | null>(null)
const actionDiagnostic = ref<DiagnosticViewModel | null>(null)
const logs = ref<string | null>(null)
const logsLoading = ref(false)
const logsDiagnostic = ref<DiagnosticViewModel | null>(null)
const artifacts = ref<AsyncState<Artifact[]>>({ kind: 'idle' })
const artifactCursor = ref<string | null>(null)
const artifactDiagnostic = ref<DiagnosticViewModel | null>(null)
const pendingArtifactDelete = ref<Artifact | null>(null)
const artifactDeleting = ref(false)
let artifactSeen = new Set<string>()

const artifactColumns: DataTableColumn[] = [
  { key: 'name', title: '名称' },
  { key: 'artifactId', title: '产物 ID' },
  { key: 'size', title: '大小', align: 'end' },
  { key: 'expiresAt', title: '到期' },
  { key: 'actions', title: '操作' },
]

const spec = computed(() => (task.value.kind === 'success' ? taskSpecOf(task.value.data) : null))
const observation = computed(() => (task.value.kind === 'success' ? task.value.data.observation : null))
const outcome = computed(() => taskOutcomeLabel(observation.value?.phase, observation.value?.reason, observation.value?.message))
/** Kueue/Job reason and message as the platform recorded them, for support only. */
const rawObservation = computed(() => [observation.value?.reason, observation.value?.message].filter(Boolean).join(' · '))
/** Queued, running and cancelling tasks keep the phase and reason fresh. */
const transitional = computed(() => task.value.kind === 'success' && ['creating', 'ready', 'deleting'].includes(task.value.data.status))
useVisiblePolling(() => load(), transitional, 5_000, 15_000)

function isExpired(artifact: Artifact) {
  return Date.parse(artifact.expiresAt) <= Date.now()
}

async function load() {
  const id = resourceId.value
  if (task.value.kind !== 'success') task.value = { kind: 'loading', message: '加载任务…' }
  const result = await getResource({ path: { id } })
  if (id !== resourceId.value) return
  if (result.error) {
    task.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'TASK_READ_FAILED', '读取任务失败。') }
    return
  }
  task.value = { kind: 'success', data: result.data }
}

/** Logs are read on demand: the Job Pod keeps them only while it exists. */
async function loadLogs() {
  const id = resourceId.value
  logsLoading.value = true
  logsDiagnostic.value = null
  try {
    const result = await getResourceLogs({ path: { id }, query: { tailLines: LOG_TAIL_LINES } })
    if (id !== resourceId.value) return
    if (result.error) {
      logsDiagnostic.value = diagnosticFromError(result.error, 'TASK_LOGS_FAILED', '读取日志失败。排队中的任务还没有日志。')
      return
    }
    logs.value = typeof result.data === 'string' ? result.data : ''
  } finally {
    logsLoading.value = false
  }
}

function artifactPage(id: string, cursor: string | undefined) {
  return listResourceArtifacts({ path: { id }, query: { limit: 50, ...(cursor ? { cursor } : {}) } })
}

async function loadArtifacts() {
  const id = resourceId.value
  artifactSeen = new Set<string>()
  artifacts.value = { kind: 'loading', message: '加载产物…' }
  try {
    const page = await readCursorPage((cursor) => artifactPage(id, cursor), undefined, artifactSeen)
    if (id !== resourceId.value) return
    artifactCursor.value = page.nextCursor
    artifacts.value = page.items.length > 0 ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    artifacts.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'TASK_ARTIFACTS_FAILED', '加载产物失败。') }
  }
}

async function loadMoreArtifacts() {
  const id = resourceId.value
  const cursor = artifactCursor.value
  const loaded = artifacts.value
  if (!cursor || loaded.kind !== 'success') return
  try {
    const page = await readCursorPage((next) => artifactPage(id, next), cursor, artifactSeen)
    artifactCursor.value = page.nextCursor
    artifacts.value = { kind: 'success', data: [...loaded.data, ...page.items] }
  } catch (error) {
    artifactDiagnostic.value = diagnosticFromError(error, 'TASK_ARTIFACTS_MORE_FAILED', '加载更多产物失败。')
  }
}

/** Each download asks the stable download path again; it re-authorizes and follows a fresh short-lived link. */
async function download(artifact: Artifact) {
  artifactDiagnostic.value = null
  const result = await downloadArtifact({ path: { artifactId: artifact.artifactId }, timeout: 0 })
  if (result.error) {
    artifactDiagnostic.value = diagnosticFromError(result.error, 'TASK_ARTIFACT_DOWNLOAD_FAILED', '下载产物失败。')
    return
  }
  if (!(result.data instanceof Blob)) {
    artifactDiagnostic.value = makeDiagnostic('TASK_ARTIFACT_DOWNLOAD_INVALID', '平台返回的产物内容无效。', false)
    return
  }
  downloadBlob(result.data, artifact.name)
}

async function runArtifactDelete() {
  const artifact = pendingArtifactDelete.value
  pendingArtifactDelete.value = null
  if (!artifact) return
  artifactDiagnostic.value = null
  artifactDeleting.value = true
  try {
    const failure = await removeArtifact(artifact.artifactId)
    if (failure) {
      artifactDiagnostic.value = failure
      return
    }
    await loadArtifacts()
  } finally {
    artifactDeleting.value = false
  }
}

/** A task being or already deleted offers no cancel even if its last phase was still running. */
function cancellable(data: Resource) {
  return data.status !== 'deleting' && data.status !== 'deleted' && taskCancellable(data.observation?.phase)
}

async function runCancel() {
  confirmCancel.value = false
  busy.value = true
  actionDiagnostic.value = null
  try {
    const result = await stopResource({ path: { id: resourceId.value }, headers: { 'Idempotency-Key': idempotencyKey() } })
    if (result.error) {
      actionDiagnostic.value = adminFailure(result.error, 'TASK_CANCEL_FAILED', '取消任务失败。').diagnostic
      return
    }
    operation.value = { statusUrl: result.data.statusUrl, label: '取消' }
  } finally {
    busy.value = false
  }
}

/** Also the retry of a delete that did not finish; the deleted task stays readable, so its published artifacts can still be deleted here. */
async function runDelete() {
  confirmDelete.value = false
  busy.value = true
  actionDiagnostic.value = null
  const id = resourceId.value
  try {
    const result = await deleteResource({ path: { id }, headers: { 'Idempotency-Key': idempotencyKey() } })
    if (result.error) {
      actionDiagnostic.value = taskDeleteFailure(result.error)
      return
    }
    operation.value = { statusUrl: result.data.statusUrl, label: '删除任务', deleteOf: id }
    void load()
  } finally {
    busy.value = false
  }
}

function onDone(snapshot: StatusSnapshot) {
  const done = operation.value
  operation.value = null
  if (!snapshot.succeeded) {
    actionDiagnostic.value = done?.deleteOf
      ? deleteIncomplete(snapshot.result, 'TASK_DELETE_INCOMPLETE', '删除任务未完成。')
      : diagnosticFromError(snapshot.result, 'TASK_OPERATION_INCOMPLETE', `${done?.label ?? '操作'}未完成。`, false)
  }
  void load()
}

watch(resourceId, () => {
  task.value = { kind: 'idle' }
  operation.value = null
  logs.value = null
  // A deleted task has no Pod left, so its logs are not asked for.
  void load().then(() => { if (task.value.kind !== 'success' || task.value.data.status !== 'deleted') void loadLogs() })
  void loadArtifacts()
}, { immediate: true })
</script>

<style scoped>
.task-detail-view {
  display: grid;
  gap: var(--space-4);
  max-width: var(--content-max-width);
  margin: 0 auto;
}

.detail-header,
.section-header {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-start;
  justify-content: space-between;
  gap: var(--space-3);
}

.detail-header h1 {
  font: var(--md-sys-headline-small);
}

.section-header h2 {
  font: var(--md-sys-title-small);
}

.actions,
.row-actions {
  display: flex;
  align-items: center;
  gap: var(--space-2);
}

.section-card {
  display: grid;
  gap: var(--space-3);
  padding: var(--space-4);
}

.facts {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(240px, 1fr));
  gap: var(--space-3);
  font: var(--md-sys-body-medium);
}

.facts dt {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-label-medium);
}

.logs {
  max-height: 480px;
  overflow: auto;
  padding: var(--space-3);
  border-radius: var(--md-sys-shape-small);
  background: var(--md-sys-color-surface-container-low);
  font-family: var(--md-sys-font-family-mono);
  font-size: 12px;
  white-space: pre-wrap;
}

.raw {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

.load-more {
  display: flex;
  justify-content: center;
  margin-top: var(--space-2);
}

.hint,
.subtitle {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}
</style>
