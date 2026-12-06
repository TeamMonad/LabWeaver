<template>
  <div class="task-list-view">
    <header class="page-header">
      <h1>任务</h1>
      <p>任务是一次性运行的工作：批任务在所选容器镜像中运行命令，把指定的输出文件发布为产物；镜像构建从输入中的 Containerfile 构建项目镜像。任务在 gVisor 中运行，由平台队列按节点分组排队，配额不足时保持排队并显示原因。</p>
    </header>

    <section v-if="!canWrite" class="md-card form-card" aria-label="只读">
      <p v-if="isOrgAdmin(role)" class="hint" data-testid="task-readonly">你以组织管理员身份访问当前项目：可以查看任务、日志和产物，也可以取消运行中的任务，不能提交或删除任务，也不能删除产物。</p>
      <p v-else class="hint" data-testid="task-readonly">你在当前项目中是 viewer，只能查看任务、日志和产物，不能提交、取消或删除任务。</p>
    </section>
    <section v-else class="md-card form-card" aria-labelledby="task-create-title">
      <h2 id="task-create-title">提交任务</h2>
      <DiagnosticBanner v-if="optionsDiagnostic" :diagnostic="optionsDiagnostic" @retry="loadOptions" />
      <form class="task-form" novalidate @submit.prevent="submit">
        <fieldset class="field">
          <legend class="field-label">类型</legend>
          <div class="row">
            <label class="checkbox">
              <input v-model="form.taskClass" type="radio" value="batch" name="task-class" data-testid="task-class-batch" />
              <span>批任务：在容器镜像中运行命令</span>
            </label>
            <label class="checkbox">
              <input v-model="form.taskClass" type="radio" value="build" name="task-class" data-testid="task-class-build" />
              <span>镜像构建：从 Containerfile 构建项目镜像</span>
            </label>
          </div>
          <span v-if="errors.taskClass" class="field-error" data-testid="task-error-taskClass">{{ errors.taskClass }}</span>
        </fieldset>

        <template v-if="form.taskClass === 'batch'">
          <label class="field">
            <span class="field-label">镜像（容器镜像）</span>
            <AppSelect v-model="form.imageId" aria-label="容器镜像" data-testid="task-image">
              <option value="" disabled>选择镜像</option>
              <option v-for="image in images" :key="image.imageId" :value="image.imageId">{{ image.name }}</option>
            </AppSelect>
            <span v-if="images.length === 0 && !optionsDiagnostic" class="hint">还没有可用的容器镜像，请联系平台管理员导入。</span>
            <span v-if="errors.imageId" class="field-error" data-testid="task-error-imageId">{{ errors.imageId }}</span>
          </label>
          <label class="field">
            <span class="field-label">命令（每行一个参数，不经过 shell）</span>
            <textarea v-model="form.argv" class="text-input mono" rows="3" placeholder="python3&#10;main.py&#10;--epochs=3" data-testid="task-argv" />
            <span class="hint">需要管道或变量展开时写成 <code>/bin/sh</code>、<code>-c</code>、<code>完整命令</code> 三行。工作目录为 <code>/workspace</code>。</span>
            <span v-if="errors.argv" class="field-error" data-testid="task-error-argv">{{ errors.argv }}</span>
          </label>
        </template>
        <label v-else class="field">
          <span class="field-label">构建出的镜像名</span>
          <input v-model.trim="form.imageName" class="text-input mono" placeholder="my-tool" data-testid="task-image-name" />
          <span class="hint">构建成功后登记为本项目的容器镜像，经自检后可在规格和任务中选用。输入产物中必须有一个放置为 <code>Containerfile</code> 的文件。</span>
          <span v-if="errors.imageName" class="field-error" data-testid="task-error-imageName">{{ errors.imageName }}</span>
        </label>

        <div class="grid">
          <label class="field">
            <span class="field-label">CPU</span>
            <input v-model.trim="form.cpu" class="text-input mono" data-testid="task-cpu" />
            <span v-if="errors.cpu" class="field-error" data-testid="task-error-cpu">{{ errors.cpu }}</span>
          </label>
          <label class="field">
            <span class="field-label">内存</span>
            <input v-model.trim="form.memory" class="text-input mono" data-testid="task-memory" />
            <span v-if="errors.memory" class="field-error" data-testid="task-error-memory">{{ errors.memory }}</span>
          </label>
          <label class="field">
            <span class="field-label">时限（秒）</span>
            <input v-model.trim="form.timeoutSeconds" class="text-input" inputmode="numeric" data-testid="task-timeout" />
            <span v-if="errors.timeoutSeconds" class="field-error" data-testid="task-error-timeoutSeconds">{{ errors.timeoutSeconds }}</span>
          </label>
          <label class="field">
            <span class="field-label">节点分组</span>
            <AppSelect v-model="form.nodeGroup" aria-label="节点分组" data-testid="task-node-group">
              <option value="">不限分组</option>
              <option v-for="group in nodeGroups" :key="group.name" :value="group.name">{{ group.name }}</option>
            </AppSelect>
            <span v-if="errors.nodeGroup" class="field-error" data-testid="task-error-nodeGroup">{{ errors.nodeGroup }}</span>
          </label>
          <label class="field">
            <span class="field-label">出网策略</span>
            <AppSelect v-model="form.egressPolicy" aria-label="出网策略" data-testid="task-egress">
              <option value="" disabled>选择出网策略</option>
              <option v-for="policy in egressPolicies" :key="policy.name" :value="policy.name">{{ policy.name }}（{{ MODE_LABEL[policy.mode] }}）</option>
            </AppSelect>
            <span v-if="errors.egressPolicy" class="field-error" data-testid="task-error-egressPolicy">{{ errors.egressPolicy }}</span>
          </label>
        </div>

        <label class="checkbox disabled" data-testid="task-gpu-row">
          <input type="checkbox" disabled data-testid="task-gpu" />
          <span>使用 GPU（本部署不可用）</span>
        </label>
        <p class="hint" data-testid="task-gpu-hint">任务运行在 gVisor 中，本部署的 GPU 在 gVisor 下不可用，带 GPU 的任务会被拒绝（<code>capability_unavailable</code>）。需要 GPU 时请使用 GPU 规格的 Sandbox 会话或直通 GPU 的 VM。</p>

        <fieldset class="field">
          <legend class="field-label">环境变量（可选）</legend>
          <div v-for="row in form.env" :key="row.key" class="row-editor">
            <input v-model.trim="row.name" class="text-input mono" placeholder="NAME" aria-label="变量名" :data-testid="`task-env-name-${row.key}`" />
            <input v-model="row.value" class="text-input mono" placeholder="值" aria-label="变量值" />
            <button type="button" class="text-button small" @click="removeEnv(row.key)">删除</button>
            <span v-if="errors.env?.[row.key]" class="field-error row-error" :data-testid="`task-error-env-${row.key}`">{{ errors.env[row.key] }}</span>
          </div>
          <div><button type="button" class="text-button small" @click="form.env.push(envRow())">添加变量</button></div>
          <span class="hint">变量值会保存在任务规格中，项目成员都能看到；不要填写密钥。</span>
          <span v-if="errors.envTotal" class="field-error">{{ errors.envTotal }}</span>
        </fieldset>

        <fieldset class="field">
          <legend class="field-label">输入产物（可选）</legend>
          <div v-for="row in form.inputs" :key="row.key" class="row-editor">
            <input v-model.trim="row.artifactId" class="text-input mono" placeholder="产物 ID" aria-label="产物 ID" :data-testid="`task-input-id-${row.key}`" />
            <input v-model.trim="row.path" class="text-input mono" placeholder="放置路径，如 data/input.csv" aria-label="放置路径" :data-testid="`task-input-path-${row.key}`" />
            <button type="button" class="text-button small" @click="removeInput(row.key)">删除</button>
            <span v-if="errors.inputs?.[row.key]" class="field-error row-error" :data-testid="`task-error-input-${row.key}`">{{ errors.inputs[row.key] }}</span>
          </div>
          <div><button type="button" class="text-button small" data-testid="task-add-input" @click="form.inputs.push(inputRow())">添加输入产物</button></div>
          <span class="hint">本项目中未到期的产物，按放置路径复制到 <code>/workspace</code>。产物 ID 可在 Sandbox 会话或任务详情的产物列表中复制。</span>
          <span v-if="errors.inputsTotal" class="field-error" data-testid="task-error-inputsTotal">{{ errors.inputsTotal }}</span>
        </fieldset>

        <label v-if="form.taskClass === 'batch'" class="field">
          <span class="field-label">输出路径（每行一个，可选）</span>
          <textarea v-model="form.outputPaths" class="text-input mono" rows="2" placeholder="result.csv&#10;plots/loss.png" data-testid="task-outputs" />
          <span class="hint">任务成功结束后，这些 <code>/workspace</code> 下的文件发布为产物。</span>
          <span v-if="errors.outputPaths" class="field-error" data-testid="task-error-outputPaths">{{ errors.outputPaths }}</span>
        </label>

        <div class="actions">
          <button type="submit" class="filled-button" :disabled="submitting || !clusterId" data-testid="task-submit">提交任务</button>
        </div>
        <DiagnosticBanner v-if="submitDiagnostic" :diagnostic="submitDiagnostic" />
      </form>
      <OperationTracker v-if="creating" :status-url="creating" label="提交任务" @done="onCreated" />
    </section>

    <section aria-labelledby="task-list-title">
      <div class="list-header">
        <h2 id="task-list-title">任务列表</h2>
        <button type="button" class="text-button small" @click="load()">刷新</button>
      </div>
      <OperationTracker v-if="deleting" :status-url="deleting.statusUrl" label="删除任务" @done="onDeleted" />
      <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" />
      <AsyncStateView :state="tasks" empty-text="当前项目还没有任务。" @retry="load()">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="data" aria-label="任务列表" interactive @row-click="open">
            <template #resourceId="{ row }">
              <RouterLink :to="detailLink(row)" @click.stop><code>{{ shortId(row.resourceId) }}</code></RouterLink>
            </template>
            <template #class="{ row }">{{ taskClassLabel(row) }}</template>
            <template #phase="{ row }">
              <GcpStatusPill :state="row.status" :label="taskStateLabel(row)" size="sm" />
            </template>
            <template #reason="{ row }">{{ row.observation?.phase === 'queued' ? taskQueueReasonLabel(row.observation.reason, row.observation.message) : '—' }}</template>
            <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
            <template #actions="{ row }">
              <button v-if="canWrite && taskDeletable(row)" type="button" class="text-button small error" :disabled="Boolean(deleting)" :data-testid="`task-delete-${row.resourceId}`" @click.stop="pendingDelete = row">删除任务</button>
              <button v-else-if="canWrite && deleteRetryable(row, deleting?.resourceId)" type="button" class="text-button small error" :disabled="Boolean(deleting)" :data-testid="`task-delete-retry-${row.resourceId}`" @click.stop="runDelete(row)">重试删除</button>
            </template>
          </DataTable>
          <div v-if="nextCursor" class="load-more">
            <button type="button" class="outlined-button small" @click="loadMore">加载更多</button>
          </div>
        </template>
      </AsyncStateView>
      <DiagnosticBanner v-if="listDiagnostic" :diagnostic="listDiagnostic" />
    </section>

    <ConfirmDialog
      :open="pendingDelete !== null"
      :title="`删除任务 ${pendingDelete ? shortId(pendingDelete.resourceId) : ''}？`"
      :description="TASK_DELETE_DESCRIPTION"
      confirm-text="删除任务"
      cancel-text="返回"
      severity="error"
      @confirm="confirmDelete"
      @cancel="pendingDelete = null"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, ref, shallowRef, watch } from 'vue'
import { RouterLink, useRouter } from 'vue-router'
import { createResource, deleteResource, listClusters, listEgressPolicySummaries, listImages, listNodeGroups, listResources } from '@labweaver/client-sdk'
import type { EgressPolicySummary, Image, NodeGroup, Resource } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import OperationTracker from '@/components/common/OperationTracker.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { useProjects } from '@/composables/useProjects'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, extractProblemDetails, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { readCursorPage } from '@/utils/cursorPagination'
import { MODE_LABEL } from '@/utils/egress'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { canMutate, isOrgAdmin } from '@/utils/projectAccess'
import { taskQueueReasonLabel } from '@/utils/queues'
import { deleteIncomplete, deleteRetryable } from '@/utils/resourceDelete'
import { envRow } from '@/utils/sandboxEnv'
import type { StatusSnapshot } from '@/utils/statusUrl'
import { TASK_DELETE_DESCRIPTION, emptyTaskForm, inputRow, taskClassLabel, taskCreateBody, taskDeletable, taskDeleteFailure, taskProblemField, taskStateLabel, validateTaskForm, type TaskErrors, type TaskForm } from '@/utils/tasks'

const router = useRouter()
const projects = useProjects()
const projectId = computed(() => projects.selectedProjectId)
const role = computed(() => projects.selectedProject?.effectiveRole ?? null)
/** Submitting and deleting are Mutate; organization administrators and viewers get the read-only notice. */
const canWrite = computed(() => canMutate(role.value))

const tasks = ref<AsyncState<Resource[]>>({ kind: 'idle' })
const nextCursor = ref<string | null>(null)
const listDiagnostic = ref<DiagnosticViewModel | null>(null)
const form = ref<TaskForm>(emptyTaskForm())
const errors = ref<TaskErrors>({})
const submitting = ref(false)
const submitDiagnostic = ref<DiagnosticViewModel | null>(null)
const creating = ref<string | null>(null)
const images = ref<Image[]>([])
const nodeGroups = ref<NodeGroup[]>([])
const egressPolicies = ref<EgressPolicySummary[]>([])
const clusterId = ref<string | null>(null)
const optionsDiagnostic = ref<DiagnosticViewModel | null>(null)
/** The delete followed in the tracker above the list, and the task it deletes. */
const deleting = ref<{ statusUrl: string; resourceId: string } | null>(null)
const pendingDelete = shallowRef<Resource | null>(null)
const actionDiagnostic = ref<DiagnosticViewModel | null>(null)
let seen = new Set<string>()

const columns: DataTableColumn[] = [
  { key: 'resourceId', title: '任务' },
  { key: 'class', title: '类型' },
  { key: 'phase', title: '阶段' },
  { key: 'reason', title: '排队原因' },
  { key: 'createdAt', title: '提交时间' },
  { key: 'actions', title: '操作' },
]

/** Queued or running tasks keep the list fresh. */
const transitional = computed(() => tasks.value.kind === 'success' && tasks.value.data.some((task) => ['creating', 'ready', 'deleting'].includes(task.status)))
useVisiblePolling(() => load(true), transitional)

function page(project: string, cursor: string | undefined) {
  return listResources({ query: { projectId: project, kind: 'task', limit: 50, ...(cursor ? { cursor } : {}) } })
}

async function load(quiet = false) {
  const project = projectId.value
  if (!project) return
  seen = new Set<string>()
  if (!quiet) tasks.value = { kind: 'loading', message: '加载任务…' }
  try {
    const result = await readCursorPage((cursor) => page(project, cursor), undefined, seen)
    if (project !== projectId.value) return
    nextCursor.value = result.nextCursor
    tasks.value = result.items.length > 0 ? { kind: 'success', data: result.items } : { kind: 'empty' }
  } catch (error) {
    if (!quiet) tasks.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'TASK_LIST_FAILED', '加载任务失败。') }
  }
}

async function loadMore() {
  const project = projectId.value
  const cursor = nextCursor.value
  const loaded = tasks.value
  if (!project || !cursor || loaded.kind !== 'success') return
  try {
    const result = await readCursorPage((next) => page(project, next), cursor, seen)
    nextCursor.value = result.nextCursor
    tasks.value = { kind: 'success', data: [...loaded.data, ...result.items] }
  } catch (error) {
    listDiagnostic.value = diagnosticFromError(error, 'TASK_LIST_MORE_FAILED', '加载更多任务失败。')
  }
}

/** Ready container images, node groups, policies and the cluster to create in. */
async function loadOptions() {
  const project = projectId.value
  if (!project) return
  optionsDiagnostic.value = null
  const [imageResult, groupResult, policyResult, clusterResult] = await Promise.all([
    listImages({ query: { kind: 'container', projectId: project } }),
    listNodeGroups(),
    listEgressPolicySummaries(),
    listClusters({ query: { limit: 50 } }),
  ])
  const failed = imageResult.error ?? groupResult.error ?? policyResult.error ?? clusterResult.error
  if (!imageResult.error) images.value = imageResult.data.items.filter((image) => image.status === 'ready')
  if (!groupResult.error) nodeGroups.value = groupResult.data.items
  if (!policyResult.error) egressPolicies.value = policyResult.data.items
  if (!clusterResult.error) clusterId.value = clusterResult.data.items[0]?.id ?? null
  if (failed) optionsDiagnostic.value = diagnosticFromError(failed, 'TASK_OPTIONS_FAILED', '加载镜像、节点分组或出网策略失败，选项可能不完整。')
  else if (!clusterId.value) optionsDiagnostic.value = diagnosticFromError(null, 'TASK_CLUSTER_MISSING', '平台没有登记集群，暂时不能提交任务。', false)
}

function removeEnv(key: number) {
  form.value.env = form.value.env.filter((row) => row.key !== key)
  if (form.value.env.length === 0) form.value.env.push(envRow())
}

function removeInput(key: number) {
  form.value.inputs = form.value.inputs.filter((row) => row.key !== key)
}

async function submit() {
  submitDiagnostic.value = null
  const project = projectId.value
  const cluster = clusterId.value
  const result = validateTaskForm(form.value)
  if ('errors' in result) {
    errors.value = result.errors
    return
  }
  errors.value = {}
  if (!project || !cluster) return
  submitting.value = true
  try {
    const created = await createResource({ headers: { 'Idempotency-Key': idempotencyKey() }, body: taskCreateBody(project, cluster, result.spec) })
    if (created.error) {
      const failure = adminFailure(created.error, 'TASK_CREATE_FAILED', '提交任务失败；表单内容已保留。')
      const problem = extractProblemDetails(created.error)
      const field = problem ? taskProblemField(problem.diagnosticCode, problem.detail, failure.references) : null
      if (field) errors.value = { [field]: failure.diagnostic.message }
      else submitDiagnostic.value = failure.diagnostic
      return
    }
    creating.value = created.data.statusUrl
    form.value = { ...emptyTaskForm(), egressPolicy: form.value.egressPolicy, nodeGroup: form.value.nodeGroup }
    void load()
  } finally {
    submitting.value = false
  }
}

function onCreated(snapshot: StatusSnapshot) {
  creating.value = null
  if (!snapshot.succeeded) submitDiagnostic.value = diagnosticFromError(snapshot.result, 'TASK_CREATE_INCOMPLETE', '提交任务未完成。', false)
  void load()
}

function confirmDelete() {
  const task = pendingDelete.value
  pendingDelete.value = null
  if (task) void runDelete(task)
}

/** Also the retry of a delete that did not finish (the task stays `deleting`). */
async function runDelete(task: Resource) {
  actionDiagnostic.value = null
  const result = await deleteResource({ path: { id: task.resourceId }, headers: { 'Idempotency-Key': idempotencyKey() } })
  if (result.error) {
    actionDiagnostic.value = taskDeleteFailure(result.error)
    return
  }
  deleting.value = { statusUrl: result.data.statusUrl, resourceId: task.resourceId }
  void load(true)
}

function onDeleted(snapshot: StatusSnapshot) {
  deleting.value = null
  if (!snapshot.succeeded) actionDiagnostic.value = deleteIncomplete(snapshot.result, 'TASK_DELETE_INCOMPLETE', '删除任务未完成。')
  void load(true)
}

function detailLink(task: Pick<Resource, 'resourceId' | 'projectId'>) {
  return { path: `/resources/tasks/${task.resourceId}`, query: { projectId: task.projectId } }
}

function open(task: Resource) {
  void router.push(detailLink(task))
}

watch(projectId, () => {
  creating.value = null
  deleting.value = null
  actionDiagnostic.value = null
  void load()
  if (canWrite.value) void loadOptions()
}, { immediate: true })
watch(canWrite, (writable) => { if (writable && !clusterId.value) void loadOptions() })
</script>

<style scoped>
.task-list-view {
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

.form-card {
  display: grid;
  gap: var(--space-3);
  padding: var(--space-5);
}

.form-card h2,
.list-header h2 {
  font: var(--md-sys-title-medium);
}

.task-form {
  display: grid;
  gap: var(--space-3);
  max-width: 880px;
}

.grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(180px, 1fr));
  gap: var(--space-3);
}

.field {
  display: grid;
  gap: var(--space-1);
  border: none;
}

.field-label {
  font: var(--md-sys-label-medium);
}

.field-error {
  color: var(--md-sys-color-error);
  font: var(--md-sys-body-small);
}

.row,
.checkbox,
.actions,
.list-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}

.checkbox.disabled {
  color: var(--md-sys-color-on-surface-variant);
}

.row-editor {
  display: grid;
  grid-template-columns: 1fr 2fr auto;
  gap: var(--space-2);
  align-items: center;
}

.row-error {
  grid-column: 1 / -1;
}

.list-header {
  justify-content: space-between;
  margin-bottom: var(--space-3);
}

.load-more {
  display: flex;
  justify-content: center;
  margin-top: var(--space-3);
}

.mono {
  font-family: var(--md-sys-font-family-mono);
}
</style>
