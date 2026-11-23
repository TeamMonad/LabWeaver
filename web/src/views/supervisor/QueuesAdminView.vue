<template>
  <div class="queues-admin-view">
    <header class="page-header">
      <h1>队列</h1>
      <p>任务（Task）在 gVisor 中运行，并由 Kueue 按节点分组排队：每个节点分组对应一个配额，任务请求超过剩余配额时保持排队，直到其他任务结束。配额只限制任务，不影响 Sandbox 会话和 VM。</p>
    </header>

    <section aria-labelledby="queue-quota-title">
      <div class="list-header">
        <h2 id="queue-quota-title">节点分组配额</h2>
        <span class="row-actions">
          <button type="button" class="text-button small" @click="load">刷新</button>
          <button type="button" class="tonal-button small" data-testid="queue-add" @click="openCreate">新增分组</button>
        </span>
      </div>
      <AsyncStateView :state="overview" empty-text="还没有队列配额。" @retry="load">
        <template #success="{ data }">
          <p class="hint" data-testid="queue-cluster-queue">ClusterQueue：<code>{{ data.clusterQueue }}</code></p>
          <p v-if="data.usage == null" class="hint" role="status" data-testid="queue-usage-unavailable">已准入用量：不可用（平台暂时读不到 ClusterQueue 状态）。</p>
          <DataTable :columns="quotaColumns" :rows="data.quotas" empty-text="还没有节点分组配额，点击“新增分组”添加。" aria-label="节点分组配额">
            <template #nodeGroup="{ row }"><code>{{ row.nodeGroup }}</code></template>
            <template v-for="resource in QUEUE_RESOURCES" :key="resource.name" #[resource.name]="{ row }">
              <span class="quota-cell">
                <span>{{ quotaValue(row, resource.name) }}</span>
                <span class="hint">已用 {{ usedValue(data, row.nodeGroup, resource.name) }}</span>
              </span>
            </template>
            <template #applied="{ row }">
              <GcpStatusPill :state="row.applied ? 'ready' : 'creating'" :label="row.applied ? '已生效' : '同步中'" size="sm" />
            </template>
            <template #actions="{ row }">
              <button type="button" class="text-button small" :data-testid="`queue-edit-${row.nodeGroup}`" @click="openEdit(row)">编辑</button>
            </template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>

    <section aria-labelledby="queue-workloads-title">
      <div class="list-header">
        <h2 id="queue-workloads-title">任务</h2>
      </div>
      <p class="hint">列出尚未结束的任务。排队原因来自 Kueue（例如配额不足时为 Pending）。</p>
      <DataTable v-if="overview.kind === 'success'" :columns="workloadColumns" :rows="overview.data.workloads" empty-text="当前没有排队或运行中的任务。" aria-label="任务">
        <template #resourceId="{ row }"><code :title="row.resourceId">{{ shortId(row.resourceId) }}</code></template>
        <template #projectId="{ row }">{{ projectName(row.projectId) }}</template>
        <template #phase="{ row }">{{ taskPhaseLabel(row.phase) }}</template>
        <template #reason="{ row }"><span v-if="row.reason" :title="row.reason">{{ taskQueueReasonLabel(row.reason, null) }}</span><template v-else>—</template></template>
        <template #actions="{ row }">
          <OperationTracker v-if="cancelling[row.resourceId]" :status-url="cancelling[row.resourceId]" label="取消" @done="(snapshot) => onCancelled(row.resourceId, snapshot)" />
          <button v-else type="button" class="text-button small error" :disabled="!taskCancellable(row.phase)" :data-testid="`queue-cancel-${row.resourceId}`" @click="pendingCancel = row">取消</button>
        </template>
      </DataTable>
      <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" />
    </section>

    <FormDialog :open="editing !== null" :title="editing?.revision ? `编辑 ${editing.nodeGroup} 的配额` : '新增节点分组配额'" :busy="saving" @close="closeDialog">
      <form id="queue-quota-form" class="dialog-form" novalidate @submit.prevent="save">
        <label class="field">
          <span class="field-label">节点分组</span>
          <input v-model.trim="form.nodeGroup" class="text-input mono" :disabled="Boolean(editing?.revision)" data-testid="queue-node-group" />
          <span v-if="errors.nodeGroup" class="field-error" data-testid="queue-error-nodeGroup">{{ errors.nodeGroup }}</span>
        </label>
        <div class="grid">
          <label class="field">
            <span class="field-label">CPU（核或毫核）</span>
            <input v-model.trim="form.cpu" class="text-input mono" data-testid="queue-cpu" />
            <span v-if="errors.cpu" class="field-error" data-testid="queue-error-cpu">{{ errors.cpu }}</span>
          </label>
          <label class="field">
            <span class="field-label">内存</span>
            <input v-model.trim="form.memory" class="text-input mono" data-testid="queue-memory" />
            <span v-if="errors.memory" class="field-error" data-testid="queue-error-memory">{{ errors.memory }}</span>
          </label>
          <label class="field">
            <span class="field-label">临时存储</span>
            <input v-model.trim="form.ephemeralStorage" class="text-input mono" data-testid="queue-ephemeral" />
            <span v-if="errors.ephemeralStorage" class="field-error" data-testid="queue-error-ephemeralStorage">{{ errors.ephemeralStorage }}</span>
          </label>
          <label class="field">
            <span class="field-label">GPU（独占，块）</span>
            <input v-model.trim="form.gpu" class="text-input" inputmode="numeric" data-testid="queue-gpu" />
            <span v-if="errors.gpu" class="field-error" data-testid="queue-error-gpu">{{ errors.gpu }}</span>
          </label>
          <label class="field">
            <span class="field-label">GPU（时间片，份）</span>
            <input v-model.trim="form.gpuShared" class="text-input" inputmode="numeric" data-testid="queue-gpu-shared" />
            <span v-if="errors.gpuShared" class="field-error" data-testid="queue-error-gpuShared">{{ errors.gpuShared }}</span>
          </label>
        </div>
        <p class="hint">分组名必须与“节点与 GPU”中的节点分组一致，否则该配额没有节点可用。本部署的任务不能使用 GPU，GPU 配额只为将来保留。</p>
      </form>
      <DiagnosticBanner v-if="saveFailure" :diagnostic="saveFailure" />
      <template #actions>
        <button type="button" class="text-button" :disabled="saving" @click="closeDialog">取消</button>
        <button type="submit" form="queue-quota-form" class="filled-button" :disabled="saving" data-testid="queue-save">保存</button>
      </template>
    </FormDialog>

    <ConfirmDialog
      :open="pendingCancel !== null"
      title="取消任务？"
      :description="`取消项目 ${pendingCancel ? projectName(pendingCancel.projectId) : ''} 的任务 ${pendingCancel ? shortId(pendingCancel.resourceId) : ''}。排队中的任务不会再被准入，运行中的任务会被终止，已产生的输出不会发布。`"
      confirm-text="取消任务"
      cancel-text="返回"
      severity="error"
      @confirm="runCancel"
      @cancel="pendingCancel = null"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, reactive, ref, shallowRef } from 'vue'
import { listAdminQueues, putAdminQueueQuota, stopResource } from '@labweaver/client-sdk'
import type { QueueOverview, QueueQuota, QueueWorkload } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import OperationTracker from '@/components/common/OperationTracker.vue'
import { useProjects } from '@/composables/useProjects'
import { diagnosticFromError, extractProblemDetails, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { idempotencyKey, ifMatch, shortId } from '@/utils/format'
import { QUEUE_RESOURCES, emptyQueueQuotaForm, flavorUsage, quotaToForm, taskCancellable, taskPhaseLabel, taskQueueReasonLabel, validateQueueQuotaForm, type QueueQuotaErrors, type QueueQuotaForm } from '@/utils/queues'
import type { StatusSnapshot } from '@/utils/statusUrl'

const projects = useProjects()
const overview = ref<AsyncState<QueueOverview>>({ kind: 'idle' })
/** The quota being edited; `revision: 0` adds a node group. */
const editing = shallowRef<{ nodeGroup: string; revision: number } | null>(null)
const form = ref<QueueQuotaForm>(emptyQueueQuotaForm())
const errors = ref<QueueQuotaErrors>({})
const saving = ref(false)
const saveFailure = ref<DiagnosticViewModel | null>(null)
const pendingCancel = shallowRef<QueueWorkload | null>(null)
const cancelling = reactive<Record<string, string>>({})
const actionDiagnostic = ref<DiagnosticViewModel | null>(null)

const quotaColumns: DataTableColumn[] = [
  { key: 'nodeGroup', title: '节点分组' },
  ...QUEUE_RESOURCES.map((resource) => ({ key: resource.name, title: resource.label })),
  { key: 'applied', title: '状态' },
  { key: 'actions', title: '操作' },
]
const workloadColumns: DataTableColumn[] = [
  { key: 'resourceId', title: '任务' },
  { key: 'projectId', title: '项目' },
  { key: 'phase', title: '阶段' },
  { key: 'reason', title: '排队原因' },
  { key: 'actions', title: '操作' },
]

const projectNames = computed(() => new Map(projects.projects.kind === 'success' ? projects.projects.data.map((project) => [project.id, project.name]) : []))

function projectName(id: string) {
  return projectNames.value.get(id) ?? shortId(id)
}

function quotaValue(quota: QueueQuota, resource: string): string {
  switch (resource) {
    case 'cpu': return quota.cpu
    case 'memory': return quota.memory
    case 'ephemeral-storage': return quota.ephemeralStorage
    case 'nvidia.com/gpu': return String(quota.gpu)
    default: return String(quota.gpuShared)
  }
}

function usedValue(data: QueueOverview, nodeGroup: string, resource: string): string {
  const usage = flavorUsage(data.usage, nodeGroup)
  if (usage === null) return '不可用'
  return usage[resource] ?? '0'
}

async function load() {
  if (overview.value.kind !== 'success') overview.value = { kind: 'loading', message: '加载队列…' }
  const result = await listAdminQueues()
  if (result.error) {
    overview.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'QUEUES_LIST_FAILED', '加载队列失败。') }
    return
  }
  overview.value = { kind: 'success', data: result.data }
}

function openCreate() {
  form.value = emptyQueueQuotaForm()
  errors.value = {}
  saveFailure.value = null
  editing.value = { nodeGroup: '', revision: 0 }
}

function openEdit(quota: QueueQuota) {
  form.value = quotaToForm(quota)
  errors.value = {}
  saveFailure.value = null
  editing.value = { nodeGroup: quota.nodeGroup, revision: quota.revision }
}

function closeDialog() {
  if (saving.value) return
  editing.value = null
}

async function save() {
  const target = editing.value
  if (!target) return
  saveFailure.value = null
  const result = validateQueueQuotaForm(form.value)
  if ('errors' in result) {
    errors.value = result.errors
    return
  }
  errors.value = {}
  saving.value = true
  try {
    const answer = await putAdminQueueQuota({ path: { nodeGroup: result.nodeGroup }, headers: { 'If-Match': ifMatch(target.revision) }, body: result.body })
    if (answer.error) {
      const failure = adminFailure(answer.error, 'QUEUE_SAVE_FAILED', '保存配额失败；表单内容已保留。').diagnostic
      if (extractProblemDetails(answer.error)?.status === 409) {
        failure.message = target.revision === 0
          ? `分组 ${result.nodeGroup} 已有配额，不能重复新增。请关闭对话框、刷新后编辑已有配额。`
          : '配额已被其他管理员修改。请关闭对话框、刷新后重新编辑；表单内容已保留。'
      }
      saveFailure.value = failure
      return
    }
    editing.value = null
    void load()
  } finally {
    saving.value = false
  }
}

async function runCancel() {
  const workload = pendingCancel.value
  pendingCancel.value = null
  if (!workload) return
  actionDiagnostic.value = null
  const result = await stopResource({ path: { id: workload.resourceId }, headers: { 'Idempotency-Key': idempotencyKey() } })
  if (result.error) {
    actionDiagnostic.value = adminFailure(result.error, 'QUEUE_CANCEL_FAILED', '取消任务失败。').diagnostic
    return
  }
  cancelling[workload.resourceId] = result.data.statusUrl
}

function onCancelled(resourceId: string, snapshot: StatusSnapshot) {
  delete cancelling[resourceId]
  if (!snapshot.succeeded) actionDiagnostic.value = diagnosticFromError(snapshot.result, 'QUEUE_CANCEL_INCOMPLETE', '取消任务未完成。', false)
  void load()
}

void load()
</script>

<style scoped>
.queues-admin-view {
  display: grid;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}

.page-header h1 {
  font: var(--md-sys-headline-small);
}

.page-header p,
.hint {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}

section {
  display: grid;
  gap: var(--space-3);
}

.list-header,
.row-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}

.list-header {
  justify-content: space-between;
}

.list-header h2 {
  font: var(--md-sys-title-medium);
}

.quota-cell {
  display: grid;
}

.dialog-form {
  display: grid;
  gap: var(--space-3);
}

.grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
  gap: var(--space-3);
}

.field {
  display: grid;
  gap: var(--space-1);
}

.field-label {
  font: var(--md-sys-label-medium);
}

.field-error {
  color: var(--md-sys-color-error);
  font: var(--md-sys-body-small);
}

.mono {
  font-family: var(--md-sys-font-family-mono);
}
</style>
