<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>工作区</h1>
      <p>从<RouterLink to="/workspaces/templates">模板</RouterLink>创建单机或多机开发环境，统一管理成员和共享目录。工作区归当前项目所有。</p>
    </header>
    <section v-if="!projectId" class="md-card lw-card" data-testid="ws-no-project">
      <p class="hint">请先选择项目，或前往<RouterLink to="/account/projects">我的项目</RouterLink>创建项目。</p>
    </section>
    <template v-else>
      <section v-if="operation" class="md-card lw-card ws-form" aria-label="创建进度">
        <OperationTracker v-if="!completion" :status-url="operation.statusUrl" label="创建工作区" @done="onCreated" />
        <p v-else-if="completion.succeeded" role="status">工作区「{{ operationName }}」已创建。</p>
        <template v-else>
          <p role="alert">工作区「{{ operationName }}」未能完成创建。请先检查已创建的资源，排除问题后可仅重试失败步骤。</p>
          <DiagnosticBanner v-for="failure in failures" :key="failure.member" :diagnostic="failure.diagnostic" :retryable="false" />
          <DiagnosticBanner v-if="retryError" :diagnostic="retryError" :retryable="false" />
          <button v-if="canWrite && completion.status === 'failed'" type="button" class="outlined-button" :disabled="submitting" data-testid="ws-retry" @click="retry">重试失败步骤</button>
        </template>
        <RouterLink :to="detailLink({ id: operation.workspaceId, projectId })" data-testid="ws-created-link">查看工作区详情</RouterLink>
      </section>
      <section class="md-card lw-card list-header-card" aria-labelledby="ws-list-title">
        <div class="list-header">
          <h2 id="ws-list-title">项目工作区</h2>
          <div class="list-actions">
            <button type="button" class="text-button small" :disabled="loading" @click="load()">刷新</button>
            <button v-if="canWrite" type="button" class="filled-button small" :disabled="submitting || (!!operation && !completion)" data-testid="ws-create-open" @click="openCreate()">创建工作区</button>
          </div>
        </div>
        <p v-if="!canWrite" class="hint" data-testid="ws-readonly">你在当前项目中没有创建权限。viewer 只能查看工作区。</p>
        <AsyncStateView :state="workspaces" empty-text="当前项目还没有工作区。" @retry="load()">
          <template #success="{ data }">
            <DataTable :columns="columns" :rows="data" aria-label="工作区列表" interactive @row-click="open">
              <template #name="{ row }">
                <RouterLink :to="detailLink(row)" @click.stop>{{ row.name }}</RouterLink>
              </template>
              <template #status="{ row }">
                <GcpStatusPill :state="row.status" :label="workspaceStateLabel(row.status)" size="sm" :tone="workspaceStatusTone(row.status)" />
                <RouterLink
                  v-if="releasePending(row)"
                  class="hint ws-release-pending"
                  :to="detailLink(row)"
                  :data-testid="`ws-release-pending-${row.id}`"
                  @click.stop
                >
                  共享卷未释放，可能继续计费 — {{ canWrite ? '去释放共享卷' : '查看共享卷' }}
                </RouterLink>
              </template>
              <template #members="{ row }">{{ memberCount(row) }}</template>
              <template #template="{ row }">{{ workspaceTemplateLabel(row, templateVersions) }}</template>
              <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
            </DataTable>
          </template>
        </AsyncStateView>
      </section>
      <ProjectContainers
        v-if="projects.selectedProject?.id === projectId"
        :key="projectId"
        :project-id="projectId"
        :writable="canWrite"
      />
    </template>

    <FormDialog :open="createOpen" title="创建工作区" :busy="submitting" data-testid="ws-create-dialog" @close="closeCreate">
      <form class="ws-form" method="post" aria-label="创建工作区" novalidate @submit.prevent="submit">
        <p>项目：{{ projects.selectedProject?.name }}</p>
        <label :for="`${id}-name`" class="ws-field">
          工作区名称
          <span :id="`${id}-hint`" class="hint">最多 120 字节，例如 40 个常用汉字。</span>
          <input :id="`${id}-name`" ref="nameField" v-model="form.name" name="name" class="text-input" required placeholder="例如：毕业设计环境" data-testid="ws-create-name" :disabled="submitting" :aria-invalid="!!nameError" :aria-describedby="nameError ? `${id}-hint ${id}-error` : `${id}-hint`" @input="nameError = ''">
          <span v-if="nameError" :id="`${id}-error`" role="alert" class="ws-form-error" data-testid="ws-error-name">{{ nameError }}</span>
        </label>
        <label :for="`${id}-cluster`" class="ws-field">
          集群
          <select :id="`${id}-cluster`" v-model="form.clusterId" class="text-input" name="cluster" required :disabled="submitting || loadingClusters" data-testid="ws-create-cluster">
            <option disabled value="">{{ loadingClusters ? '正在加载集群…' : '请选择集群' }}</option>
            <option v-for="cluster in clusters" :key="cluster.id" :value="cluster.id">{{ cluster.name }} · {{ cluster.status === 'ready' ? '就绪' : '状态未知' }}</option>
          </select>
        </label>
        <DiagnosticBanner v-if="clusterError" :diagnostic="clusterError" :retryable="true" @retry="loadClusters" />
        <p v-else-if="clusterUnknown" class="hint">未获取到集群就绪状态。仍可提交，实际可用性以创建结果为准。</p>
        <label :for="`${id}-template`" class="ws-field">
          模板版本（可选）
          <select :id="`${id}-template`" v-model="form.templateVersionId" class="text-input" name="template" data-testid="ws-create-template" :disabled="submitting || loadingTemplates" @change="submitDiagnostic = null">
            <option value="">不使用模板（只有项目共享目录）</option>
            <option v-if="form.templateVersionId && !selected" :value="form.templateVersionId" disabled>{{ loadingTemplates ? '正在加载模板…' : '所选模板不可用，请重新选择' }}</option>
            <option v-for="version in selectableTemplates" :key="version.id" :value="version.id">{{ templateVersionLabel(version) }} · {{ templateVisibilityLabel(version.visibility) }}</option>
          </select>
        </label>
        <DiagnosticBanner v-if="templateError" :diagnostic="templateError" :retryable="true" @retry="loadTemplateOptions" />
        <p v-else-if="form.templateVersionId && !selected && !loadingTemplates" class="ws-form-error" role="alert">找不到所选版本。请核对当前项目和模板权限，不会自动改为空工作区。</p>
        <template v-if="selected">
          <ul v-if="selected.resources.length" class="machines">
            <li v-for="item in preview" :key="item.name">{{ item.name }} · {{ item.description }}</li>
          </ul>
          <fieldset v-if="parameters.length" class="ws-form">
            <legend>模板参数（填写 JSON 值，文本须加双引号）</legend>
            <label v-for="([key, parameter], index) in parameters" :key="key" class="ws-field" :for="`${id}-param-${index}`">
              {{ key }} · {{ parameter.default == null ? '必填' : `留空使用默认值 ${JSON.stringify(parameter.default)}` }}
              <input :id="`${id}-param-${index}`" v-model="parameterInputs[key]" class="text-input" :name="`parameter-${index}`" :required="parameter.default == null" :disabled="submitting" :data-testid="`ws-param-${index}`">
            </label>
          </fieldset>
        </template>
        <p class="hint">共享目录 /workspace：{{ sharedDirectoryLabel(selected ?? {}) }}。同项目、同集群复用，删除工作区后仍保留，并可能继续计费；删除后可在已删除工作区详情的「项目共享卷」区输入共享卷 ID 释放。请核对项目配额与余额。</p>
        <DiagnosticBanner v-if="submitDiagnostic" :diagnostic="submitDiagnostic" :retryable="false" />
        <div class="ws-form-actions">
          <button type="button" class="text-button" :disabled="submitting" @click="closeCreate">取消</button>
          <button type="submit" class="filled-button" :disabled="submitting || loadingClusters || loadingTemplates" data-testid="ws-create-submit">{{ submitting ? '正在提交…' : '创建' }}</button>
        </div>
      </form>
    </FormDialog>
  </div>
</template>
<script setup lang="ts">
import { computed, nextTick, reactive, ref, shallowRef, useId, watch } from 'vue'
import { RouterLink, useRoute, useRouter } from 'vue-router'
import { createWorkspace, listClusters, listTemplates, listWorkspaces, retryWorkspaceOperation } from '@labweaver/client-sdk'
import type { AcceptedWorkspaceOperation, Cluster, TemplateVersion, Workspace, WorkspaceOperation } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import OperationTracker from '@/components/common/OperationTracker.vue'
import ProjectContainers from '@/components/resources/ProjectContainers.vue'
import { useProjects } from '@/composables/useProjects'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure, referenceLabel } from '@/utils/adminDiagnostics'
import { collectCursorPages } from '@/utils/cursorPagination'
import { formatTimestamp, idempotencyKey } from '@/utils/format'
import { canMutate } from '@/utils/projectAccess'
import type { StatusSnapshot } from '@/utils/statusUrl'
import { availableToProject, groupTemplates, sharedDirectoryLabel, templateMemberSummary, templateVersionLabel, templateVisibilityLabel, workspaceStateLabel, workspaceStatusTone, workspaceTemplateLabel, workspaceTransitional } from '@/utils/workspace'
const route = useRoute()
const router = useRouter()
const projects = useProjects()
const id = useId()
const projectId = computed(() => projects.selectedProjectId)
const canWrite = computed(() => canMutate(projects.selectedProject?.effectiveRole))
const workspaces = shallowRef<AsyncState<Workspace[]>>({ kind: 'idle' })
const templateVersions = shallowRef<TemplateVersion[]>([])
const clusters = shallowRef<Cluster[]>([])
const createOpen = ref(false)
const submitting = ref(false)
const loadingTemplates = ref(false)
const loadingClusters = ref(false)
const submitDiagnostic = ref<DiagnosticViewModel | null>(null)
const templateError = ref<DiagnosticViewModel | null>(null)
const clusterError = ref<DiagnosticViewModel | null>(null)
const retryError = ref<DiagnosticViewModel | null>(null)
const operation = shallowRef<AcceptedWorkspaceOperation | null>(null)
const operationName = ref('')
const completion = shallowRef<StatusSnapshot | null>(null)
const form = reactive({ name: '', templateVersionId: '', clusterId: '' })
const clusterUnknown = computed(() => clusters.value.find((cluster) => cluster.id === form.clusterId)?.status === 'unknown')
const nameError = ref('')
const nameField = ref<HTMLInputElement>()
const selected = computed(() => templateVersions.value.find((item) => item.id === form.templateVersionId))
const TEST_TEMPLATE_PATTERN = /^(partial|upgrade|managed-network)-[0-9a-f]{8}/i
const selectableTemplates = computed(() => templateVersions.value.filter((v) => v.id === form.templateVersionId || !TEST_TEMPLATE_PATTERN.test(v.name)))
const parameters = computed(() => Object.entries(selected.value?.parameters ?? {}))
const parameterDrafts = reactive(new Map<string, Record<string, string>>())
const parameterInputs = computed(() => parameterDrafts.get(form.templateVersionId)!)
watch(() => form.templateVersionId, (version) => {
  if (version && !parameterDrafts.has(version)) parameterDrafts.set(version, Object.create(null))
}, { flush: 'sync' })
const preview = computed(() => selected.value?.resources.map((resource) => ({
  name: resource.name, description: templateMemberSummary(resource),
})))
const failures = computed(() => {
  const result = completion.value?.result as WorkspaceOperation | undefined
  return result?.results.filter((item) => item.status === 'failed').map((item) => {
    const diagnostic = diagnosticFromError(item.diagnostic, 'WORKSPACE_CREATE_INCOMPLETE', '创建失败，请检查镜像、规格和项目可用配额。', false)
    diagnostic.message = `${item.logicalName}：${diagnostic.message}`
    return { member: item.logicalName, diagnostic }
  }) ?? []
})
const columns: DataTableColumn[] = [
  { key: 'name', title: '名称' },
  { key: 'status', title: '状态' },
  { key: 'members', title: '成员数' },
  { key: 'template', title: '模板' },
  { key: 'createdAt', title: '创建时间' },
]
const loading = computed(() => workspaces.value.kind === 'loading')
const transitional = computed(() => workspaces.value.kind === 'success' && workspaces.value.data.some(workspaceTransitional))
useVisiblePolling(() => load(true), transitional)
function memberCount(workspace: Workspace) {
  return workspace.resources.filter((item) => !item.shared).length
}
function detailLink(workspace: Pick<Workspace, 'id' | 'projectId'>) {
  return { path: `/workspaces/${workspace.id}`, query: { projectId: workspace.projectId } }
}
function releasePending(workspace: Workspace) {
  return workspace.status === 'deleted'
    && workspace.resources.some((binding) => binding.shared && binding.deletePolicy === 'retain' && binding.logicalName === 'project-work')
}
function open(workspace: Workspace) {
  void router.push(detailLink(workspace))
}
async function load(quiet = false) {
  const project = projectId.value
  if (!project) return
  if (!quiet) workspaces.value = { kind: 'loading', message: '加载工作区…' }
  try {
    const result = await collectCursorPages((cursor) => listWorkspaces({ query: { limit: 200, ...(cursor ? { cursor } : {}) } }))
    if (project !== projectId.value) return
    const mine = result.items.filter((item) => item.projectId === project)
    workspaces.value = mine.length > 0 ? { kind: 'success', data: mine } : { kind: 'empty' }
  } catch (error) {
    if (!quiet && project === projectId.value) workspaces.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'WORKSPACE_LIST_FAILED', '加载工作区失败。') }
  }
}
async function loadTemplateOptions() {
  const project = projectId.value
  if (!project) return
  loadingTemplates.value = true
  templateError.value = null
  try {
    const result = await collectCursorPages((cursor) => listTemplates({ query: { limit: 200, ...(cursor ? { cursor } : {}) } }))
    if (project === projectId.value) templateVersions.value = groupTemplates(result.items.filter((item) => availableToProject(item, project))).flatMap((group) => group.versions)
  } catch (error) {
    if (project === projectId.value) templateError.value = diagnosticFromError(error, 'WORKSPACE_TEMPLATE_OPTIONS_FAILED', '加载模板失败，请重试。')
  } finally {
    if (project === projectId.value) loadingTemplates.value = false
  }
}
async function loadClusters() {
  if (loadingClusters.value) return
  loadingClusters.value = true
  clusterError.value = null
  try {
    const result = await collectCursorPages((cursor) => listClusters({ query: { limit: 50, ...(cursor ? { cursor } : {}) } }))
    clusters.value = result.items
    if (!clusters.value.some((item) => item.id === form.clusterId)) form.clusterId = clusters.value.length === 1 ? clusters.value[0].id : ''
    if (!clusters.value.length) clusterError.value = makeDiagnostic('WORKSPACE_CLUSTER_MISSING', '没有已登记的集群，请联系管理员。')
  } catch (error) {
    clusterError.value = diagnosticFromError(error, 'WORKSPACE_CLUSTERS_FAILED', '读取集群失败，请重试。')
  } finally {
    loadingClusters.value = false
  }
}
function openCreate(versionId = '') {
  form.name = ''
  parameterDrafts.clear()
  form.templateVersionId = versionId
  form.clusterId = ''
  nameError.value = ''
  submitDiagnostic.value = null
  createOpen.value = true
  if (!loadingTemplates.value) void loadTemplateOptions()
  void loadClusters()
}
function closeCreate() {
  createOpen.value = false
  if (route.query.templateVersionId) void router.replace({ query: { ...route.query, templateVersionId: undefined } })
}
function reject(message: string) {
  submitDiagnostic.value = makeDiagnostic('WORKSPACE_INPUT_INVALID', message)
}
let pending: { json: string; key: string } | undefined
async function submit() {
  if (submitting.value) return
  submitDiagnostic.value = null
  const project = projectId.value
  const name = form.name.trim()
  nameError.value = !name ? '请输入工作区名称。' : new TextEncoder().encode(name).length > 120 ? '名称最多 120 字节，请缩短名称。' : ''
  if (nameError.value) {
    await nextTick()
    nameField.value?.focus()
    return
  }
  if (!project || !canWrite.value) return reject('请先选择有创建权限的项目。')
  if (clusterError.value || !form.clusterId || loadingClusters.value) return reject('请选择一个已登记的集群。')
  if (form.templateVersionId && (!selected.value || templateError.value || loadingTemplates.value)) return reject('请选择当前项目可用的模板版本。')
  const values: Record<string, unknown> = Object.create(null)
  for (const [key, parameter] of parameters.value) {
    const raw = parameterInputs.value[key]?.trim()
    if (!raw && parameter.default == null) return reject(`请填写必填参数「${key}」。`)
    if (!raw) continue
    try {
      values[key] = JSON.parse(raw)
    } catch {
      return reject(`参数「${key}」不是有效的 JSON 值，文本请加双引号。`)
    }
  }
  const body = {
    projectId: project,
    clusterId: form.clusterId,
    name,
    ...(selected.value ? { templateVersionId: selected.value.id } : {}),
    ...(Object.keys(values).length ? { parameters: values } : {}),
  }
  const json = JSON.stringify(body)
  if (pending?.json !== json) pending = { json, key: idempotencyKey() }
  submitting.value = true
  try {
    const result = await createWorkspace({ headers: { 'Idempotency-Key': pending.key }, body })
    if (project !== projectId.value) return
    if (result.error) {
      const failure = adminFailure(result.error, 'WORKSPACE_CREATE_FAILED', '创建工作区失败；表单内容已保留。')
      if (failure.references.length) failure.diagnostic.nextStep = failure.references.map(referenceLabel).join('；')
      submitDiagnostic.value = failure.diagnostic
      return
    }
    pending = undefined
    operationName.value = name
    closeCreate()
    completion.value = null
    operation.value = result.data
    retryError.value = null
    void load(true)
  } catch (error) {
    submitDiagnostic.value = diagnosticFromError(error, 'WORKSPACE_CREATE_FAILED', '提交结果未知，请检查网络后用相同内容重试。')
  } finally {
    submitting.value = false
  }
}
async function retry() {
  if (!operation.value || submitting.value) return
  submitting.value = true
  retryError.value = null
  try {
    const result = await retryWorkspaceOperation({ path: { id: operation.value.operationId }, headers: { 'Idempotency-Key': idempotencyKey() } })
    if (result.error) throw result.error
    operation.value = result.data
    completion.value = null
  } catch (error) {
    retryError.value = diagnosticFromError(error, 'WORKSPACE_RETRY_FAILED', '重试失败，请核对工作区状态。')
  } finally {
    submitting.value = false
  }
}
function onCreated(snapshot: StatusSnapshot) {
  completion.value = snapshot
  void load()
}
watch(projectId, () => {
  operation.value = null
  completion.value = null
  createOpen.value = false
  templateVersions.value = []
  void load()
  void loadTemplateOptions()
}, { immediate: true })
watch([projectId, canWrite, () => route.query.templateVersionId], ([project, writable, version]) => {
  if (writable && project && project === route.query.projectId && typeof version === 'string' && version) openCreate(version)
}, { immediate: true })
</script>
<style scoped>
.lw-page { display: grid; gap: var(--space-5); }
.list-header-card { display: grid; gap: var(--space-3); padding: var(--space-5); }
.list-header { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-2); }
.list-actions { display: flex; gap: var(--space-2); }
.ws-form { display: grid; min-inline-size: 0; gap: var(--space-3); overflow-wrap: anywhere; }
fieldset { padding: var(--space-2); border: 1px solid var(--md-sys-color-outline-variant); }
.ws-field { display: grid; min-inline-size: 0; gap: var(--space-1); font: var(--md-sys-label-large); }
.text-input { min-inline-size: 0; }
.machines { padding-inline-start: var(--space-4); }
.ws-form-error { color: var(--md-sys-color-error); font: var(--md-sys-body-small); }
.ws-form-actions { display: flex; justify-content: flex-end; gap: var(--space-2); }
.ws-release-pending { display: block; overflow-wrap: anywhere; }
@media (pointer: coarse) { button, .text-input { min-block-size: 3rem; font-size: 1rem; } }
</style>
