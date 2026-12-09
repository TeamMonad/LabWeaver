<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>工作区</h1>
      <p>工作区把模板里的多台机器（容器、虚拟机、任务）组织成一个开发环境：共享目录、依赖启动顺序和统一的启停与升级。成员跟随项目——owner 和 editor 可以创建、启停、升级和删除，viewer 只能查看。</p>
    </header>

    <section v-if="!projectId" class="md-card lw-card" data-testid="ws-no-project">
      <p class="hint">请先在页面右上角选择或创建一个项目，工作区属于项目。</p>
    </section>

    <template v-else>
      <div v-if="creating" class="md-card lw-card ws-creating">
        <OperationTracker :status-url="creating" label="创建工作区" @done="onCreated" />
      </div>

      <section class="md-card lw-card list-header-card" aria-labelledby="ws-list-title">
        <div class="list-header">
          <h2 id="ws-list-title">项目工作区</h2>
          <div class="list-actions">
            <button type="button" class="text-button small" :disabled="loading" @click="load()">刷新</button>
            <button v-if="canWrite" type="button" class="filled-button small" data-testid="ws-create-open" @click="openCreate">创建工作区</button>
          </div>
        </div>
        <p v-if="!canWrite" class="hint" data-testid="ws-readonly">你在当前项目中是 viewer，只能查看工作区。</p>
        <AsyncStateView :state="workspaces" empty-text="当前项目还没有工作区。" @retry="load()">
          <template #success>
            <DataTable :columns="columns" :rows="mine" aria-label="工作区列表" interactive @row-click="open">
              <template #name="{ row }">
                <RouterLink :to="detailLink(row)" @click.stop>
                  <code>{{ row.name }}</code>
                </RouterLink>
              </template>
              <template #status="{ row }">
                <GcpStatusPill :state="row.status" :label="workspaceStateLabel(row.status)" size="sm" :tone="workspaceStatusTone(row.status)" />
              </template>
              <template #members="{ row }">{{ row.resources.length }}</template>
              <template #template="{ row }">{{ workspaceTemplateLabel(row, templateVersions) }}</template>
              <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
            </DataTable>
          </template>
        </AsyncStateView>
      </section>
    </template>

    <FormDialog :open="createOpen" title="创建工作区" :busy="submitting" data-testid="ws-create-dialog" @close="createOpen = false">
      <form class="ws-form" novalidate @submit.prevent="submit">
        <label class="ws-field">
          <span class="ws-field-label">名称</span>
          <input v-model.trim="form.name" class="text-input" placeholder="例如：毕业设计环境" maxlength="120" data-testid="ws-create-name" />
          <span v-if="errors.name" class="ws-form-error" data-testid="ws-error-name">{{ errors.name }}</span>
        </label>
        <label class="ws-field">
          <span class="ws-field-label">模板版本（可选）</span>
          <AppSelect v-model="form.templateVersionId" aria-label="模板版本" data-testid="ws-create-template">
            <option value="">不使用模板（空工作区，之后逐个添加机器）</option>
            <option v-for="version in templateVersions" :key="version.id" :value="version.id">
              {{ templateVersionLabel(version) }} · {{ templateVisibilityLabel(version.visibility) }}
            </option>
          </AppSelect>
          <span class="hint">模板定义机器清单、依赖顺序与共享目录；不选模板时创建空工作区。</span>
        </label>
        <p class="hint">成员跟随项目：owner、editor 可操作，viewer 只读。共享目录的大小与 backing 由所选模板定义。</p>
        <DiagnosticBanner v-if="submitDiagnostic" :diagnostic="submitDiagnostic" />
        <div class="ws-form-actions">
          <button type="button" class="text-button" @click="createOpen = false">取消</button>
          <button type="submit" class="filled-button" :disabled="submitting" data-testid="ws-create-submit">创建</button>
        </div>
      </form>
    </FormDialog>
  </div>
</template>
<script setup lang="ts">
import { computed, reactive, ref, watch } from 'vue'
import { RouterLink, useRouter } from 'vue-router'
import { createWorkspace, listClusters, listTemplates, listWorkspaces } from '@labweaver/client-sdk'
import type { TemplateVersion, Workspace } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import OperationTracker from '@/components/common/OperationTracker.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { useProjects } from '@/composables/useProjects'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { collectCursorPages } from '@/utils/cursorPagination'
import { formatTimestamp, idempotencyKey } from '@/utils/format'
import { canMutate } from '@/utils/projectAccess'
import type { StatusSnapshot } from '@/utils/statusUrl'
import { groupTemplates, templateVersionLabel, templateVisibilityLabel, workspaceStateLabel, workspaceStatusTone, workspaceTemplateLabel, workspaceTransitional } from '@/utils/workspace'
const router = useRouter()
const projects = useProjects()
const projectId = computed(() => projects.selectedProjectId)
const role = computed(() => projects.selectedProject?.effectiveRole ?? null)
const canWrite = computed(() => canMutate(role.value))
const workspaces = ref<AsyncState<Workspace[]>>({ kind: 'idle' })
const templateVersions = ref<TemplateVersion[]>([])
const createOpen = ref(false)
const submitting = ref(false)
const submitDiagnostic = ref<DiagnosticViewModel | null>(null)
const creating = ref<string | null>(null)
const form = reactive({ name: '', templateVersionId: '' })
const errors = reactive<{ name?: string }>({})
let clusterId: string | null = null
const columns: DataTableColumn[] = [
  { key: 'name', title: '名称' },
  { key: 'status', title: '状态' },
  { key: 'members', title: '成员数' },
  { key: 'template', title: '模板' },
  { key: 'createdAt', title: '创建时间' },
]
const mine = computed(() => (workspaces.value.kind === 'success' ? workspaces.value.data.filter((item) => item.projectId === projectId.value) : []))
const loading = computed(() => workspaces.value.kind === 'loading')
const transitional = computed(() => mine.value.some(workspaceTransitional))
useVisiblePolling(() => load(true), transitional)

function detailLink(workspace: Workspace) {
  return { path: `/workspaces/${workspace.id}`, query: { projectId: workspace.projectId } }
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
    workspaces.value = result.items.length > 0 ? { kind: 'success', data: result.items } : { kind: 'empty' }
  } catch (error) {
    if (!quiet) workspaces.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'WORKSPACE_LIST_FAILED', '加载工作区失败。') }
  }
}
async function loadTemplateOptions() {
  try {
    const result = await collectCursorPages((cursor) => listTemplates({ query: { limit: 200, ...(cursor ? { cursor } : {}) } }))
    templateVersions.value = groupTemplates(result.items).flatMap((group) => group.versions)
  } catch (error) {
    submitDiagnostic.value = diagnosticFromError(error, 'WORKSPACE_TEMPLATE_OPTIONS_FAILED', '加载模板失败，创建时可能缺少模板选项。')
  }
}
async function loadCluster() {
  if (clusterId) return
  try {
    const result = await listClusters({ query: { limit: 50 } })
    if (!result.error) clusterId = result.data.items[0]?.id ?? null
  } catch {
    clusterId = null
  }
}
function openCreate() {
  form.name = ''
  form.templateVersionId = ''
  errors.name = undefined
  submitDiagnostic.value = null
  createOpen.value = true
  void loadTemplateOptions()
  void loadCluster()
}
async function submit() {
  submitDiagnostic.value = null
  const project = projectId.value
  const name = form.name.trim()
  if (!name) {
    errors.name = '请输入工作区名称。'
    return
  }
  if ([...name].length > 120) {
    errors.name = '名称最多 120 个字符。'
    return
  }
  errors.name = undefined
  if (!project || !clusterId) {
    submitDiagnostic.value = diagnosticFromError(null, 'WORKSPACE_CLUSTER_MISSING', '平台没有登记集群或项目已变化，暂时不能创建工作区。', false)
    return
  }
  submitting.value = true
  try {
    const result = await createWorkspace({
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: {
        projectId: project,
        clusterId: clusterId,
        name,
        ...(form.templateVersionId ? { templateVersionId: form.templateVersionId } : {}),
      },
    })
    if (result.error) {
      submitDiagnostic.value = adminFailure(result.error, 'WORKSPACE_CREATE_FAILED', '创建工作区失败；表单内容已保留。').diagnostic
      return
    }
    createOpen.value = false
    creating.value = result.data.statusUrl
    void load(true)
  } finally {
    submitting.value = false
  }
}
function onCreated(snapshot: StatusSnapshot) {
  creating.value = null
  if (!snapshot.succeeded) submitDiagnostic.value = diagnosticFromError(snapshot.result, 'WORKSPACE_CREATE_INCOMPLETE', '创建工作区未完成。', false)
  void load()
}
watch(projectId, () => {
  creating.value = null
  createOpen.value = false
  void load()
  void loadTemplateOptions()
}, { immediate: true })
</script>
<style scoped>
.lw-page { display: grid; gap: var(--space-5); }
.list-header-card { display: grid; gap: var(--space-3); padding: var(--space-5); }
.list-header { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-2); }
.list-header h2 { font: var(--md-sys-title-medium); }
.list-actions { display: flex; gap: var(--space-2); }
.hint { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.ws-creating { padding: var(--space-4); }
.ws-form { display: grid; gap: var(--space-3); }
.ws-field { display: grid; gap: var(--space-1); }
.ws-field-label { font: var(--md-sys-label-medium); }
.ws-form-error { color: var(--md-sys-color-error); font: var(--md-sys-body-small); }
.ws-form-actions { display: flex; justify-content: flex-end; gap: var(--space-2); }
</style>