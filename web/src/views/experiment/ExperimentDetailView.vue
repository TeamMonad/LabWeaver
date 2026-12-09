<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1 data-testid="experiment-title">{{ experiment?.title ?? '实验' }}</h1>
      <p>实验的发布、作业与延期。教师发布 Release、创建与重置作业、登记延期；成绩册与提交在下方页签。</p>
    </header>

    <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" :severity="actionDiagnostic.severity" />

    <AsyncStateView :state="experimentState" empty-text="实验不存在。" @retry="loadAll">
      <template #success="{ data }">
        <div v-if="experiment && data.id === experiment.id" class="experiment-detail">
          <section class="md-card lw-card" aria-labelledby="experiment-overview-title">
            <h2 id="experiment-overview-title">概览</h2>
            <dl class="experiment-overview">
              <div><dt>课程</dt><dd>{{ experiment.courseId ? `<code class="lw-mono">${shortId(experiment.courseId)}</code>` : '独立实验' }}</dd></div>
              <div><dt>项目</dt><dd><code class="lw-mono">{{ shortId(experiment.projectId) }}</code></dd></div>
              <div><dt>创建时间</dt><dd>{{ formatTimestamp(experiment.createdAt) }}</dd></div>
            </dl>
          </section>

          <nav v-if="isStaff" class="lw-tabs" role="tablist" aria-label="实验页签">
            <button
              v-for="t in tabs"
              :key="t.id"
              type="button"
              role="tab"
              class="lw-tab"
              :class="{ active: tab === t.id }"
              :aria-selected="tab === t.id"
              :data-testid="`experiment-tab-${t.id}`"
              @click="tab = t.id"
            >{{ t.label }}</button>
          </nav>

          <section v-if="tab === 'releases'" class="md-card lw-card" aria-labelledby="experiment-releases-title">
            <div class="section-header">
              <h2 id="experiment-releases-title">发布</h2>
              <button type="button" class="filled-button small" data-testid="release-publish-open" @click="publishOpen = true">发布 Release</button>
            </div>
            <AsyncStateView :state="releases" empty-text="还没有发布。" @retry="loadReleases">
              <template #success="{ data }">
                <DataTable :columns="releaseColumns" :rows="data" aria-label="Release 列表">
                  <template #version="{ row }">v{{ row.version }}</template>
                  <template #title="{ row }">{{ row.snapshot.title }}</template>
                  <template #gradeVisibility="{ row }">{{ GRADE_VISIBILITY_LABEL[row.snapshot.gradeVisibility ?? 'after_release'] ?? row.snapshot.gradeVisibility }}</template>
                  <template #evalLimit="{ row }">{{ row.snapshot.evalLimit ? `${row.snapshot.evalLimit} 次` : '不限' }}</template>
                  <template #graderTemplate="{ row }">{{ GRADER_TEMPLATE_LABEL[row.snapshot.graderTemplate ?? 'custom'] ?? row.snapshot.graderTemplate }}</template>
                  <template #rubric="{ row }">{{ row.snapshot.rubric?.length ?? 0 }} 项</template>
                  <template #dueAt="{ row }">{{ formatTimestamp(row.snapshot.dueAt) }}</template>
                </DataTable>
              </template>
            </AsyncStateView>
          </section>

          <section v-else-if="tab === 'assignments'" class="md-card lw-card" aria-labelledby="experiment-assignments-title">
            <div class="section-header">
              <h2 id="experiment-assignments-title">作业</h2>
              <button type="button" class="filled-button small" data-testid="assignment-create-open" @click="openAssignment">创建作业</button>
            </div>
            <AsyncStateView :state="assignments" empty-text="还没有作业。" @retry="loadAssignments">
              <template #success="{ data }">
                <DataTable :columns="assignmentColumns" :rows="data" aria-label="作业列表">
                  <template #id="{ row }"><code class="lw-mono">{{ shortId(row.id) }}</code></template>
                  <template #releaseId="{ row }"><code class="lw-mono">{{ shortId(row.releaseId) }}</code></template>
                  <template #projectId="{ row }"><code class="lw-mono">{{ shortId(row.projectId) }}</code></template>
                  <template #status="{ row }">
                    <GcpStatusPill :state="row.preview ? 'preview' : row.status" :label="row.preview ? '预览' : row.status" size="sm" />
                  </template>
                  <template #actions="{ row }">
                    <button v-if="!row.preview" type="button" class="danger-button small" :data-testid="`assignment-reset-${row.id}`" @click="openReset(row)">重置</button>
                  </template>
                </DataTable>
              </template>
            </AsyncStateView>
          </section>

          <section v-else-if="tab === 'extensions'" class="md-card lw-card" aria-labelledby="experiment-extensions-title">
            <div class="section-header">
              <h2 id="experiment-extensions-title">延期</h2>
              <button type="button" class="filled-button small" data-testid="extension-grant-open" @click="openExtension">登记延期</button>
            </div>
            <AsyncStateView :state="extensions" empty-text="还没有延期。" @retry="loadExtensions">
              <template #success="{ data }">
                <DataTable :columns="extensionColumns" :rows="data" aria-label="延期列表">
                  <template #subjectId="{ row }"><code class="lw-mono">{{ row.subjectId ?? '—' }}</code></template>
                  <template #groupId="{ row }"><code class="lw-mono">{{ row.groupId ? shortId(row.groupId) : '—' }}</code></template>
                  <template #dueAt="{ row }">{{ formatTimestamp(row.dueAt) }}</template>
                  <template #grantedBy="{ row }">{{ row.grantedBy }}</template>
                </DataTable>
              </template>
            </AsyncStateView>
          </section>
        </div>
      </template>
    </AsyncStateView>

    <PublishReleaseDialog :open="publishOpen" :busy="publishBusy" @close="publishOpen = false" @publish="publishRelease" />

    <FormDialog :open="assignmentOpen" title="创建作业" :busy="assignmentBusy" @close="assignmentOpen = false">
      <p class="lw-hint">为指定 Release 创建学生作业环境。课程内可省略项目，平台会为学生建隐藏项目。</p>
      <label class="lw-field">
        <span class="lw-field-label">Release ID</span>
        <input v-model.trim="assignmentForm.releaseId" class="text-input lw-mono" data-testid="assignment-release" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">集群 ID</span>
        <input v-model.trim="assignmentForm.clusterId" class="text-input lw-mono" data-testid="assignment-cluster" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">项目 ID（课程内可省略）</span>
        <input v-model.trim="assignmentForm.projectId" class="text-input lw-mono" data-testid="assignment-project" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">学生 Subject ID（留空为批量）</span>
        <input v-model.trim="assignmentForm.subjectId" class="text-input lw-mono" data-testid="assignment-subject" />
      </label>
      <template #actions>
        <button type="button" class="text-button" @click="assignmentOpen = false">取消</button>
        <button type="button" class="filled-button" :disabled="assignmentBusy" data-testid="assignment-submit" @click="createAssignment">创建</button>
      </template>
    </FormDialog>

    <FormDialog :open="extensionOpen" title="登记延期" :busy="extensionBusy" @close="extensionOpen = false">
      <label class="lw-field">
        <span class="lw-field-label">学生 Subject ID（留空为小组或全班）</span>
        <input v-model.trim="extensionForm.subjectId" class="text-input lw-mono" data-testid="extension-subject" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">小组 ID（可选）</span>
        <input v-model.trim="extensionForm.groupId" class="text-input lw-mono" data-testid="extension-group" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">新截止时间</span>
        <AppDateTimePicker v-model="extensionForm.dueAt" data-testid="extension-due" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">原因</span>
        <input v-model.trim="extensionForm.reason" class="text-input" data-testid="extension-reason" />
      </label>
      <span v-if="extensionError" class="lw-form-error" data-testid="extension-error">{{ extensionError }}</span>
      <template #actions>
        <button type="button" class="text-button" @click="extensionOpen = false">取消</button>
        <button type="button" class="filled-button" :disabled="extensionBusy" data-testid="extension-submit" @click="grantExtension">登记</button>
      </template>
    </FormDialog>

    <ConfirmDialog
      :open="resetTarget !== null"
      title="重置作业"
      description="重置会按当前 Release 重建学生环境，机器保留访问网络 IP。建议先导出需要保留的产物。此操作需要二次确认。"
      confirm-text="重置"
      severity="error"
      @confirm="runReset"
      @cancel="resetTarget = null"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { useRoute } from 'vue-router'
import {
  experimentCreateAssignment,
  experimentGet,
  experimentGrantExtension,
  experimentListAssignments,
  experimentListExtensions,
  experimentListReleases,
  experimentPublishRelease,
  experimentResetAssignment,
} from '@labweaver/client-sdk'
import type { Assignment, Experiment, Extension, ExperimentPublishRelease, Release } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import AppDateTimePicker from '@/components/form/AppDateTimePicker.vue'
import { useMe } from '@/composables/useAccount'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { readCursorPage } from '@/utils/cursorPagination'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { GRADER_TEMPLATE_LABEL, GRADE_VISIBILITY_LABEL } from './labels'
import { useCourseRole } from './useCourseRole'
import PublishReleaseDialog from './components/PublishReleaseDialog.vue'

const route = useRoute()
const experimentId = computed(() => (typeof route.params.experimentId === 'string' ? route.params.experimentId : null))
const { me, load: loadMe } = useMe()
const { isStaff: courseIsStaff, load: loadRole } = useCourseRole(() => experiment.value?.courseId ?? null)

const experimentState = ref<AsyncState<Experiment>>({ kind: 'idle' })
const experiment = ref<Experiment | null>(null)
const releases = ref<AsyncState<Release[]>>({ kind: 'idle' })
const assignments = ref<AsyncState<Assignment[]>>({ kind: 'idle' })
const extensions = ref<AsyncState<Extension[]>>({ kind: 'idle' })
const actionDiagnostic = ref<(DiagnosticViewModel & { severity?: 'error' | 'warning' | 'info' }) | null>(null)
const tab = ref<'releases' | 'assignments' | 'extensions'>('releases')

const publishOpen = ref(false)
const publishBusy = ref(false)
const assignmentOpen = ref(false)
const assignmentBusy = ref(false)
const assignmentForm = ref({ releaseId: '', clusterId: '', projectId: '', subjectId: '' })
const extensionOpen = ref(false)
const extensionBusy = ref(false)
const extensionForm = ref({ subjectId: '', groupId: '', dueAt: '', reason: '' })
const extensionError = ref('')
const resetTarget = ref<Assignment | null>(null)

const tabs = [
  { id: 'releases', label: '发布' },
  { id: 'assignments', label: '作业' },
  { id: 'extensions', label: '延期' },
] as const

const platformIsTeacher = computed(() => {
  if (me.value.kind !== 'success') return false
  const roles = me.value.data.roles
  return roles.includes('teacher') || roles.includes('platform_admin')
})
const isStaff = computed(() => (experiment.value?.courseId ? courseIsStaff.value : platformIsTeacher.value))

const releaseColumns: DataTableColumn[] = [
  { key: 'version', title: '版本' },
  { key: 'title', title: '标题' },
  { key: 'gradeVisibility', title: '成绩可见性' },
  { key: 'evalLimit', title: '评测次数' },
  { key: 'graderTemplate', title: '评分模板' },
  { key: 'rubric', title: '评分项' },
  { key: 'dueAt', title: '截止时间' },
]
const assignmentColumns: DataTableColumn[] = [
  { key: 'id', title: '作业 ID' },
  { key: 'releaseId', title: 'Release' },
  { key: 'projectId', title: '项目' },
  { key: 'status', title: '状态' },
  { key: 'actions', title: '操作' },
]
const extensionColumns: DataTableColumn[] = [
  { key: 'subjectId', title: '学生' },
  { key: 'groupId', title: '小组' },
  { key: 'dueAt', title: '新截止时间' },
  { key: 'reason', title: '原因' },
  { key: 'grantedBy', title: '登记人' },
]

async function loadExperiment() {
  const id = experimentId.value
  if (!id) {
    experimentState.value = { kind: 'error', diagnostic: makeDiagnostic('EXPERIMENT_ID_MISSING', '缺少实验 ID。', false) }
    return
  }
  experimentState.value = { kind: 'loading', message: '加载实验…' }
  const result = await experimentGet({ path: { id } })
  if (result.error) {
    experimentState.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'EXPERIMENT_LOAD_FAILED', '加载实验失败。') }
    return
  }
  experiment.value = result.data
  experimentState.value = { kind: 'success', data: result.data }
}

async function loadReleases() {
  const id = experimentId.value
  if (!id) return
  releases.value = { kind: 'loading' }
  try {
    const page = await readCursorPage((cursor) => experimentListReleases({ path: { id }, query: { limit: 50, ...(cursor ? { cursor } : {}) } }))
    releases.value = page.items.length > 0 ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    releases.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'EXPERIMENT_RELEASES_FAILED', '加载发布失败。') }
  }
}
async function loadAssignments() {
  const id = experimentId.value
  if (!id) return
  assignments.value = { kind: 'loading' }
  try {
    const page = await readCursorPage((cursor) => experimentListAssignments({ path: { id }, query: { limit: 50, ...(cursor ? { cursor } : {}) } }))
    assignments.value = page.items.length > 0 ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    assignments.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'EXPERIMENT_ASSIGNMENTS_FAILED', '加载作业失败。') }
  }
}
async function loadExtensions() {
  const id = experimentId.value
  if (!id) return
  extensions.value = { kind: 'loading' }
  try {
    const page = await readCursorPage((cursor) => experimentListExtensions({ path: { id }, query: { limit: 50, ...(cursor ? { cursor } : {}) } }))
    extensions.value = page.items.length > 0 ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    extensions.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'EXPERIMENT_EXTENSIONS_FAILED', '加载延期失败。') }
  }
}

async function loadAll() {
  await loadExperiment()
  await loadMe()
  if (experiment.value?.courseId) await loadRole()
  if (isStaff.value) await Promise.all([loadReleases(), loadAssignments(), loadExtensions()])
}

function ok(message: string): DiagnosticViewModel & { severity: 'info' } {
  return { ...makeDiagnostic('EXPERIMENT_OK', message, false), retryable: false, severity: 'info' }
}

async function publishRelease(body: ExperimentPublishRelease) {
  const id = experimentId.value
  if (!id) return
  publishBusy.value = true
  try {
    const result = await experimentPublishRelease({ path: { id }, headers: { 'Idempotency-Key': idempotencyKey() }, body })
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_PUBLISH_FAILED', '发布 Release 失败。')
      return
    }
    publishOpen.value = false
    actionDiagnostic.value = ok(`已发布 v${result.data.version}。`)
    await loadReleases()
  } finally {
    publishBusy.value = false
  }
}

function openAssignment() {
  assignmentForm.value = { releaseId: '', clusterId: '', projectId: '', subjectId: '' }
  assignmentOpen.value = true
}
async function createAssignment() {
  const id = experimentId.value
  if (!id || !assignmentForm.value.releaseId.trim() || !assignmentForm.value.clusterId.trim()) return
  assignmentBusy.value = true
  try {
    const subject = assignmentForm.value.subjectId.trim()
    const result = await experimentCreateAssignment({
      path: { id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: {
        releaseId: assignmentForm.value.releaseId.trim(),
        clusterId: assignmentForm.value.clusterId.trim(),
        projectId: assignmentForm.value.projectId.trim() || null,
        subject: subject ? { issuer: 'keycloak', subjectId: subject } : null,
      },
    })
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_ASSIGNMENT_CREATE_FAILED', '创建作业失败。')
      return
    }
    assignmentOpen.value = false
    actionDiagnostic.value = ok('作业已受理，环境正在创建。')
    await loadAssignments()
  } finally {
    assignmentBusy.value = false
  }
}

function openReset(assignment: Assignment) {
  resetTarget.value = assignment
}
async function runReset() {
  const target = resetTarget.value
  resetTarget.value = null
  if (!target) return
  const result = await experimentResetAssignment({
    path: { id: target.id },
    headers: { 'Idempotency-Key': idempotencyKey() },
    body: { confirm: true },
  })
  if (result.error) {
    actionDiagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_RESET_FAILED', '重置作业失败。')
    return
  }
  actionDiagnostic.value = ok('作业重置已受理。')
  await loadAssignments()
}

function openExtension() {
  extensionForm.value = { subjectId: '', groupId: '', dueAt: '', reason: '' }
  extensionError.value = ''
  extensionOpen.value = true
}
async function grantExtension() {
  const id = experimentId.value
  if (!id) return
  extensionError.value = ''
  if (!extensionForm.value.dueAt) {
    extensionError.value = '请选择新的截止时间。'
    return
  }
  if (!extensionForm.value.reason.trim()) {
    extensionError.value = '请填写延期原因。'
    return
  }
  extensionBusy.value = true
  try {
    const result = await experimentGrantExtension({
      path: { id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: {
        subjectId: extensionForm.value.subjectId.trim() || null,
        groupId: extensionForm.value.groupId.trim() || null,
        dueAt: extensionForm.value.dueAt,
        reason: extensionForm.value.reason.trim(),
      },
    })
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_EXTENSION_FAILED', '登记延期失败。')
      return
    }
    extensionOpen.value = false
    actionDiagnostic.value = ok('延期已登记。')
    await loadExtensions()
  } finally {
    extensionBusy.value = false
  }
}

onMounted(() => void loadAll())
</script>

<style scoped>
.experiment-detail { display: grid; gap: var(--space-4); }
.experiment-overview { display: grid; grid-template-columns: repeat(auto-fill, minmax(220px, 1fr)); gap: var(--space-3); }
.experiment-overview dt { font: var(--md-sys-label-medium); color: var(--md-sys-color-on-surface-variant); }
.experiment-overview dd { margin: 0; font: var(--md-sys-body-medium); }
.section-header { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-3); margin-bottom: var(--space-3); }
.section-header h2 { font: var(--md-sys-title-medium); margin-right: auto; }
</style>