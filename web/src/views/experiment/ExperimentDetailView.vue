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

          <nav class="lw-tabs" role="tablist" aria-label="实验页签">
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

          <section v-else-if="tab === 'submissions'" class="md-card lw-card" aria-labelledby="experiment-submissions-title">
            <div class="section-header">
              <h2 id="experiment-submissions-title">提交</h2>
              <button type="button" class="filled-button small" data-testid="submission-create-open" @click="submitOpen = true">提交作业</button>
            </div>
            <p class="lw-hint">提交会冻结你环境中指定路径的文件，评测次数上限由 Release 决定；迟交只标记不扣分。点开一条提交可查看评测与申诉。</p>
            <AsyncStateView :state="submissions" empty-text="还没有提交。" @retry="loadSubmissions">
              <template #success="{ data }">
                <DataTable :columns="submissionColumns" :rows="data" aria-label="提交列表" interactive @row-click="openSubmission">
                  <template #id="{ row }"><code class="lw-mono">{{ shortId(row.id) }}</code></template>
                  <template #status="{ row }">
                    <GcpStatusPill :state="row.status" :label="SUBMISSION_STATUS_LABEL[row.status] ?? row.status" size="sm" />
                  </template>
                  <template #late="{ row }">{{ row.late ? '迟交' : '准时' }}</template>
                  <template #manifest="{ row }">{{ row.manifest.length }} 个文件</template>
                  <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
                </DataTable>
              </template>
            </AsyncStateView>
          </section>

          <section v-else-if="tab === 'gradebook'" class="md-card lw-card" aria-labelledby="experiment-gradebook-title">
            <div class="section-header">
              <h2 id="experiment-gradebook-title">成绩册</h2>
              <div class="lw-actions">
                <button type="button" class="outlined-button small" :disabled="exporting" data-testid="gradebook-export" @click="exportGradebook">导出 CSV</button>
                <button type="button" class="filled-button small" data-testid="gradebook-release" @click="releaseConfirm = true">发布成绩</button>
              </div>
            </div>
            <p class="lw-hint">总分 = 自动分 + 人工评分项。发布前学生看不到分数（由 Release 的成绩可见性决定）。人工评分项按最新 Release 的评分项填写。</p>
            <AsyncStateView :state="gradebook" empty-text="还没有成绩。" @retry="loadGradebook">
              <template #success="{ data }">
                <div v-for="grade in data" :key="`${grade.assignmentId}:${grade.attemptId ?? 'none'}`" class="grade-row" :data-testid="`gradebook-row-${grade.assignmentId}`">
                  <div class="grade-summary">
                    <span>作业 <code class="lw-mono">{{ shortId(grade.assignmentId) }}</code></span>
                    <span v-if="grade.attemptId">尝试 <code class="lw-mono">{{ shortId(grade.attemptId) }}</code></span>
                    <span>自动分：{{ scoreText(grade.score) }}</span>
                    <span>人工分：{{ grade.manual ?? '—' }}</span>
                    <span data-testid="gradebook-total">总分：{{ gradeTotalText(grade) }}</span>
                    <GcpStatusPill :state="grade.pending ? 'pending' : 'active'" :label="grade.pending ? '待评' : grade.released ? '已发布' : '未发布'" size="sm" />
                  </div>
                  <div v-if="grade.attemptId && latestRubric.length" class="grade-rubric">
                    <label v-for="item in latestRubric" :key="item.id" class="grade-rubric-field">
                      <span class="lw-field-label">{{ item.label }}（满分 {{ item.max }}）</span>
                      <input
                        class="text-input"
                        inputmode="decimal"
                        :data-testid="`rubric-score-${grade.attemptId}-${item.id}`"
                        :value="rubricDraft[`${grade.attemptId}:${item.id}`] ?? ''"
                        @input="rubricDraft[`${grade.attemptId}:${item.id}`] = ($event.target as HTMLInputElement).value"
                      />
                    </label>
                    <button type="button" class="text-button small" :data-testid="`rubric-save-${grade.assignmentId}`" @click="saveRubricScores(grade)">保存评分项</button>
                  </div>
                </div>
              </template>
            </AsyncStateView>
          </section>
        </div>
      </template>
    </AsyncStateView>

    <PublishReleaseDialog :open="publishOpen" :busy="publishBusy" @close="publishOpen = false" @publish="publishRelease" />

    <FormDialog :open="submitOpen" title="提交作业" :busy="submitBusy" @close="submitOpen = false">
      <p class="lw-hint">填写你的作业 ID 与环境资源 ID，并列出要冻结的路径。提交内容由后端按路径冻结。</p>
      <label class="lw-field">
        <span class="lw-field-label">作业 ID</span>
        <input v-model.trim="submitForm.assignmentId" class="text-input lw-mono" data-testid="submit-assignment" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">环境资源 ID</span>
        <input v-model.trim="submitForm.resourceId" class="text-input lw-mono" data-testid="submit-resource" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">要冻结的路径（每行一个）</span>
        <textarea v-model="submitForm.paths" class="text-input lw-mono" rows="3" data-testid="submit-paths"></textarea>
      </label>
      <template #actions>
        <button type="button" class="text-button" @click="submitOpen = false">取消</button>
        <button type="button" class="filled-button" :disabled="submitBusy" data-testid="submit-confirm" @click="createSubmission">提交</button>
      </template>
    </FormDialog>

    <SubmissionDetailDialog :open="selectedSubmission !== null" :submission="selectedSubmission" :is-staff="isStaff" @close="selectedSubmission = null" @resolved="loadGradebook" />

    <ConfirmDialog
      :open="releaseConfirm"
      title="发布成绩"
      description="发布后学生将看到本次实验的成绩（受 Release 的成绩可见性约束）。请确认人工评分项已填写完毕。此操作需要二次确认。"
      confirm-text="发布成绩"
      severity="warning"
      @confirm="releaseGrades"
      @cancel="releaseConfirm = false"
    />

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
  experimentExportGradebook,
  experimentGet,
  experimentGradebook,
  experimentGrantExtension,
  experimentListAssignments,
  experimentListExtensions,
  experimentListReleases,
  experimentListSubmissions,
  experimentPublishRelease,
  experimentReleaseGrades,
  experimentResetAssignment,
  experimentSetRubricScores,
  experimentSubmit,
} from '@labweaver/client-sdk'
import type { Assignment, Experiment, Extension, ExperimentPublishRelease, Grade, Release, Submission } from '@labweaver/client-sdk'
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
import { downloadBlob } from '@/utils/sandbox'
import { GRADER_TEMPLATE_LABEL, GRADE_VISIBILITY_LABEL, SUBMISSION_STATUS_LABEL, gradeTotalText, scoreText } from './labels'
import { useCourseRole } from './useCourseRole'
import PublishReleaseDialog from './components/PublishReleaseDialog.vue'
import SubmissionDetailDialog from './components/SubmissionDetailDialog.vue'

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
const tab = ref<'submissions' | 'releases' | 'assignments' | 'extensions' | 'gradebook'>('submissions')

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
const submissions = ref<AsyncState<Submission[]>>({ kind: 'idle' })
const submitOpen = ref(false)
const submitBusy = ref(false)
const submitForm = ref({ assignmentId: '', resourceId: '', paths: '' })
const selectedSubmission = ref<Submission | null>(null)
const gradebook = ref<AsyncState<Grade[]>>({ kind: 'idle' })
const releaseConfirm = ref(false)
const releasing = ref(false)
const exporting = ref(false)
const rubricDraft = ref<Record<string, string>>({})

const tabs = computed(() => {
  const all: { id: typeof tab.value; label: string }[] = [{ id: 'submissions', label: '提交' }]
  if (isStaff.value) {
    all.push(
      { id: 'releases', label: '发布' },
      { id: 'assignments', label: '作业' },
      { id: 'extensions', label: '延期' },
      { id: 'gradebook', label: '成绩册' },
    )
  }
  return all
})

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
const submissionColumns: DataTableColumn[] = [
  { key: 'id', title: '提交 ID' },
  { key: 'status', title: '状态' },
  { key: 'late', title: '迟交' },
  { key: 'manifest', title: '文件' },
  { key: 'createdAt', title: '提交时间' },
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

async function loadSubmissions() {
  const id = experimentId.value
  if (!id) return
  submissions.value = { kind: 'loading' }
  try {
    const page = await readCursorPage((cursor) => experimentListSubmissions({ path: { id }, query: { limit: 50, ...(cursor ? { cursor } : {}) } }))
    submissions.value = page.items.length > 0 ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    submissions.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'EXPERIMENT_SUBMISSIONS_FAILED', '加载提交失败。') }
  }
}
async function loadGradebook() {
  const id = experimentId.value
  if (!id) return
  gradebook.value = { kind: 'loading' }
  try {
    const page = await readCursorPage((cursor) => experimentGradebook({ path: { id }, query: { limit: 100, ...(cursor ? { cursor } : {}) } }))
    gradebook.value = page.items.length > 0 ? { kind: 'success', data: page.items } : { kind: 'empty' }
    rubricDraft.value = {}
  } catch (error) {
    gradebook.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'EXPERIMENT_GRADEBOOK_FAILED', '加载成绩册失败。') }
  }
}

async function loadAll() {
  await loadExperiment()
  await loadMe()
  if (experiment.value?.courseId) await loadRole()
  await loadSubmissions()
  if (isStaff.value) await Promise.all([loadReleases(), loadAssignments(), loadExtensions(), loadGradebook()])
}

const latestRubric = computed(() => {
  if (releases.value.kind !== 'success') return []
  const newest = [...releases.value.data].sort((a, b) => b.version - a.version)[0]
  return newest?.snapshot.rubric ?? []
})

function openSubmission(submission: Submission) {
  selectedSubmission.value = submission
}
async function createSubmission() {
  const id = experimentId.value
  if (!id || !submitForm.value.assignmentId.trim() || !submitForm.value.resourceId.trim()) return
  submitBusy.value = true
  try {
    const paths = submitForm.value.paths.split('\n').map((line) => line.trim()).filter(Boolean)
    const result = await experimentSubmit({
      path: { id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { assignmentId: submitForm.value.assignmentId.trim(), resourceId: submitForm.value.resourceId.trim(), paths },
    })
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_SUBMIT_FAILED', '提交失败。')
      return
    }
    submitOpen.value = false
    submitForm.value = { assignmentId: '', resourceId: '', paths: '' }
    actionDiagnostic.value = ok('提交已受理，评测已开始。')
    await loadSubmissions()
  } finally {
    submitBusy.value = false
  }
}
async function releaseGrades() {
  const id = experimentId.value
  releaseConfirm.value = false
  if (!id) return
  releasing.value = true
  try {
    const result = await experimentReleaseGrades({ path: { id }, headers: { 'Idempotency-Key': idempotencyKey() } })
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_RELEASE_FAILED', '发布成绩失败。')
      return
    }
    actionDiagnostic.value = ok(`成绩已于 ${formatTimestamp(result.data.releasedAt)} 发布。`)
    await loadGradebook()
  } finally {
    releasing.value = false
  }
}
async function exportGradebook() {
  const id = experimentId.value
  if (!id) return
  exporting.value = true
  try {
    const result = await experimentExportGradebook({ path: { id }, responseType: 'text' })
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_EXPORT_FAILED', '导出成绩册失败。')
      return
    }
    const body: unknown = result.data
    if (typeof body !== 'string') {
      actionDiagnostic.value = makeDiagnostic('EXPERIMENT_EXPORT_INVALID', '平台没有返回 CSV 内容。', false)
      return
    }
    downloadBlob(new Blob([body], { type: 'text/csv;charset=utf-8' }), `gradebook-${id}.csv`)
  } finally {
    exporting.value = false
  }
}
async function saveRubricScores(grade: Grade) {
  const id = experimentId.value
  if (!id || !grade.attemptId) return
  const prefix = `${grade.attemptId}:`
  const items = Object.entries(rubricDraft.value)
    .filter(([key, score]) => key.startsWith(prefix) && score.trim() !== '')
    .map(([key, score]) => ({ rubricItemId: key.slice(prefix.length), score: score.trim() }))
  if (items.length === 0) {
    actionDiagnostic.value = makeDiagnostic('EXPERIMENT_RUBRIC_EMPTY', '请至少填写一项评分项分数。', false)
    return
  }
  const result = await experimentSetRubricScores({
    path: { id },
    headers: { 'Idempotency-Key': idempotencyKey() },
    body: { attemptId: grade.attemptId, items },
  })
  if (result.error) {
    actionDiagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_RUBRIC_FAILED', '保存评分项失败。')
    return
  }
  actionDiagnostic.value = ok(`人工评分已保存（合计 ${result.data.manual}）。`)
  await loadGradebook()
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
.grade-row { display: grid; gap: var(--space-2); padding: var(--space-3); border: 1px solid var(--md-sys-color-outline-variant); border-radius: var(--md-sys-shape-medium); }
.grade-summary { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-3); font: var(--md-sys-body-medium); }
.grade-rubric { display: flex; flex-wrap: wrap; align-items: flex-end; gap: var(--space-3); }
.grade-rubric-field { display: grid; gap: var(--space-1); min-width: 140px; }
</style>