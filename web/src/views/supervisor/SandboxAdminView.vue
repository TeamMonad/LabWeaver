<template>
  <div class="sandbox-admin-view">
    <header class="page-header">
      <h1>Sandbox 管理</h1>
      <p>全部项目中的 Sandbox 会话。CPU 与内存来自监控系统的实际观测；没有观测样本时显示“不可用”。</p>
    </header>
    <form class="filters" role="search" aria-label="筛选会话" @submit.prevent="load">
      <label class="field">
        <span class="field-label">用户标识（subject）</span>
        <input v-model.trim="filters.subjectId" class="text-input mono" placeholder="完整的用户标识" data-testid="admin-filter-user" @change="load" />
      </label>
      <label class="field">
        <span class="field-label">项目</span>
        <AppSelect v-model="filters.projectId" aria-label="项目" data-testid="admin-filter-project" @update:model-value="load">
          <option value="">全部项目</option>
          <option v-for="project in projectOptions" :key="project.id" :value="project.id">{{ project.name }}</option>
        </AppSelect>
      </label>
      <label class="field">
        <span class="field-label">状态</span>
        <AppSelect v-model="filters.status" aria-label="状态" data-testid="admin-filter-status" @update:model-value="load">
          <option value="">全部状态</option>
          <option v-for="(label, status) in SANDBOX_STATUS_LABEL" :key="status" :value="status">{{ label }}</option>
        </AppSelect>
      </label>
      <button type="button" class="text-button small" :disabled="rows.kind === 'loading'" @click="load">刷新</button>
    </form>
    <AsyncStateView :state="rows" empty-text="没有符合条件的会话。" @retry="load">
      <template #success="{ data }">
        <DataTable :columns="columns" :rows="data" aria-label="全部会话">
          <template #sandboxId="{ row }">
            <RouterLink :to="{ path: `/sandboxes/${row.sandbox.sandboxId}`, query: { projectId: row.sandbox.projectId } }"><code>{{ shortId(row.sandbox.sandboxId) }}</code></RouterLink>
          </template>
          <template #owner="{ row }">
            <span class="owner" :title="row.sandbox.issuer">
              <code>{{ row.sandbox.subjectId }}</code>
              <span v-if="row.sandbox.consumerId" class="muted">应用 {{ shortId(row.sandbox.consumerId) }}{{ row.sandbox.tenantId ? ` · 租户 ${row.sandbox.tenantId}` : '' }}</span>
            </span>
          </template>
          <template #project="{ row }">{{ projectName(row.sandbox.projectId) }}</template>
          <template #status="{ row }">
            <GcpStatusPill :state="row.sandbox.status" :label="SANDBOX_STATUS_LABEL[row.sandbox.status as SandboxStatus]" size="sm" />
          </template>
          <template #cpu="{ row }"><span :class="{ muted: row.metrics.cpu === METRIC_UNAVAILABLE }" data-testid="admin-cpu">{{ row.metrics.cpu }}</span></template>
          <template #memory="{ row }"><span :class="{ muted: row.metrics.memory === METRIC_UNAVAILABLE }" data-testid="admin-memory">{{ row.metrics.memory }}</span></template>
          <template #expiry="{ row }">
            <span class="expiry">空闲 {{ formatTimestamp(row.sandbox.idleExpiresAt) }}<br />最长 {{ formatTimestamp(row.sandbox.maxExpiresAt) }}</span>
          </template>
          <template #actions="{ row }">
            <OperationTracker
              v-if="deletions[row.sandbox.sandboxId]"
              :status-url="deletions[row.sandbox.sandboxId]"
              label="清理"
              @done="() => reloadRow(row.sandbox.sandboxId)"
            />
            <button
              v-else
              type="button"
              class="text-button small error"
              :disabled="row.sandbox.status === 'deleted' || row.sandbox.status === 'deleting'"
              @click="pendingDelete = row.sandbox"
            >
              删除
            </button>
          </template>
        </DataTable>
        <div v-if="nextCursor" class="load-more">
          <button type="button" class="outlined-button small" :disabled="loadingMore" @click="loadMore">{{ loadingMore ? '加载中…' : '加载更多会话' }}</button>
        </div>
      </template>
    </AsyncStateView>
    <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" />
    <ConfirmDialog
      :open="pendingDelete !== null"
      title="删除会话？"
      description="删除会取消该会话排队和运行中的命令、关闭终端，并回收容器及其磁盘。已发布的产物在保留期内仍可下载。"
      confirm-text="删除"
      severity="error"
      @confirm="removePending"
      @cancel="pendingDelete = null"
    />
  </div>
</template>
<script setup lang="ts">
import { computed, onUnmounted, reactive, ref, shallowRef } from 'vue'
import { RouterLink } from 'vue-router'
import { deleteSandbox, getSandbox, listSandboxes } from '@labweaver/client-sdk'
import type { Sandbox, SandboxStatus } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import OperationTracker from '@/components/common/OperationTracker.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { useCursorList } from '@/composables/useCursorList'
import { useProjects } from '@/composables/useProjects'
import { diagnosticFromError, type DiagnosticViewModel } from '@/types/async'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { METRIC_UNAVAILABLE, SANDBOX_STATUS_LABEL, metricsView, readSandboxMetrics, type MetricsView } from '@/utils/sandbox'
interface AdminRow {
  sandbox: Sandbox
  metrics: MetricsView
}
const METRICS_CONCURRENCY = 6
const projects = useProjects()
const filters = reactive<{ subjectId: string; projectId: string; status: '' | SandboxStatus }>({ subjectId: '', projectId: '', status: '' })
const deletions = reactive<Record<string, string>>({})
const pendingDelete = shallowRef<Sandbox | null>(null)
const actionDiagnostic = ref<DiagnosticViewModel | null>(null)
let metricsGeneration = 0
let metricsQueue: { row: AdminRow; gen: number }[] = []
let activeMetrics = 0
let unmounted = false
const columns: DataTableColumn[] = [
  { key: 'sandboxId', title: '会话' },
  { key: 'owner', title: '用户' },
  { key: 'project', title: '项目' },
  { key: 'status', title: '状态' },
  { key: 'cpu', title: 'CPU', align: 'end' },
  { key: 'memory', title: '内存', align: 'end' },
  { key: 'expiry', title: '到期' },
  { key: 'actions', title: '操作' },
]
const projectOptions = computed(() => (projects.projects.kind === 'success' ? projects.projects.data : []))
const projectNameMap = computed(() => new Map(projectOptions.value.map((project) => [project.id, project.name])))
function projectName(id: string) {
  return projectNameMap.value.get(id) ?? shortId(id)
}
function drainMetricsQueue() {
  while (!unmounted && activeMetrics < METRICS_CONCURRENCY && metricsQueue.length > 0) {
    const task = metricsQueue.shift()!
    if (task.gen !== metricsGeneration) continue
    activeMetrics += 1
    void readSandboxMetrics(task.row.sandbox)
      .then((metrics) => {
        if (!unmounted && task.gen === metricsGeneration) task.row.metrics = metrics
      })
      .finally(() => {
        activeMetrics -= 1
        drainMetricsQueue()
      })
  }
}
function enrich(sandbox: Sandbox): AdminRow {
  const row = reactive<AdminRow>({ sandbox, metrics: metricsView(null) })
  metricsQueue.push({ row, gen: metricsGeneration })
  drainMetricsQueue()
  return row
}
const { state: rows, nextCursor, loadingMore, load: loadList, loadMore } = useCursorList<Sandbox, AdminRow>({
  fetchPage: (cursor) => listSandboxes({
    query: {
      limit: 50,
      ...(filters.projectId ? { projectId: filters.projectId } : {}),
      ...(filters.status ? { status: filters.status } : {}),
      ...(filters.subjectId ? { subjectId: filters.subjectId } : {}),
      ...(cursor ? { cursor } : {}),
    },
  }),
  loadingMessage: '加载会话…',
  loadErrorCode: 'SANDBOX_ADMIN_LIST_FAILED',
  loadErrorMessage: '加载会话失败。',
  moreErrorCode: 'SANDBOX_ADMIN_LIST_MORE_FAILED',
  moreErrorMessage: '加载更多会话失败。',
  transform: (items) => items.map(enrich),
  onMoreError: (diagnostic) => { actionDiagnostic.value = diagnostic },
})
function load() {
  metricsGeneration += 1
  metricsQueue = []
  return loadList()
}
onUnmounted(() => {
  unmounted = true
  metricsGeneration += 1
  metricsQueue = []
})
async function reloadRow(sandboxId: string) {
  const result = await getSandbox({ path: { id: sandboxId } })
  if (result.error || rows.value.kind !== 'success') return
  rows.value = { kind: 'success', data: rows.value.data.map((row) => (row.sandbox.sandboxId === sandboxId ? enrich(result.data) : row)) }
}
async function removePending() {
  const sandbox = pendingDelete.value
  pendingDelete.value = null
  if (!sandbox) return
  actionDiagnostic.value = null
  const result = await deleteSandbox({ path: { id: sandbox.sandboxId }, headers: { 'Idempotency-Key': idempotencyKey() } })
  if (result.error) {
    actionDiagnostic.value = diagnosticFromError(result.error, 'SANDBOX_DELETE_FAILED', '删除会话失败。')
    return
  }
  deletions[sandbox.sandboxId] = result.data.statusUrl
  void reloadRow(sandbox.sandboxId)
}
void load()
</script>
<style scoped>
.sandbox-admin-view {
  display: grid;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}
.page-header p, .muted { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.filters {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-end;
  gap: var(--space-3);
}
.field { display: grid; gap: var(--space-1); min-width: 200px; }
.owner { display: grid; gap: 2px; word-break: break-all; }
.expiry { font: var(--md-sys-body-small); }
</style>
