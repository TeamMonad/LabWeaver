<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <RouterLink v-if="experimentId && evaluation" :to="{ path: `/experiments/experiments/${experimentId}`, query: { submission: evaluation.submissionId } }">返回实验提交</RouterLink>
      <h1>评测详情</h1>
      <p>评测的判定、得分、测试点与证据。证据无效的评测会转人工复核，不会记为 0 分。</p>
    </header>

    <DiagnosticBanner v-if="actionDiagnostic && !regradeOpen" :diagnostic="actionDiagnostic" :severity="actionDiagnostic.severity" :retryable="false" />

    <AsyncStateView :state="evaluationState" empty-text="评测不存在。" @retry="reload">
      <template #success="{ data: evaluation }">
        <div class="evaluation-detail">
          <section v-if="evaluation.status === 'manually_graded'" class="md-card lw-card" data-testid="evaluation-reviewed">
            <h2>已完成人工评分</h2>
            <p>原评分证据无效，未采用评分器输出。最终成绩和发布状态以成绩册为准。</p>
            <p v-if="currentGrade && (canRegrade || currentGrade.released) && currentGrade.score">成绩册总分：{{ scoreText(currentGrade.score) }} · {{ currentGrade.released ? '学生可见' : '尚未发布' }}</p>
            <p v-else-if="currentGrade && !currentGrade.released">尚未发布，请在教师发布后查看。</p>
            <DiagnosticBanner v-if="grades.kind === 'error'" :diagnostic="grades.diagnostic" @retry="loadGrades" />
            <RouterLink v-if="experimentId" :to="{ path: `/experiments/experiments/${experimentId}`, query: { tab: 'gradebook' } }">查看实验成绩</RouterLink>
          </section>
          <section v-else-if="invalidEvidence" class="md-card lw-card evaluation-invalid" aria-labelledby="eval-invalid-title" data-testid="evaluation-invalid">
            <h2 id="eval-invalid-title">证据无效，转人工复核</h2>
            <p>评分器未能产生可信证据。这次评测<b>不计为 0 分</b>，也不会替代已有的有效成绩。请由教师或负责本班的助教独立复核。</p>
          </section>

          <section class="md-card lw-card" aria-labelledby="eval-overview-title">
            <div class="section-header">
              <h2 id="eval-overview-title">概览</h2>
              <span role="status"><GcpStatusPill :state="evaluation.status" :label="EVALUATION_STATUS_LABEL[evaluation.status] ?? evaluation.status" /></span>
              <button type="button" class="text-button" @click="reload">刷新评测</button>
            </div>
            <dl class="evaluation-overview">
              <div><dt>评测 ID</dt><dd><code class="lw-mono">{{ shortId(evaluation.id) }}</code></dd></div>
              <div><dt>提交 ID</dt><dd><code class="lw-mono">{{ shortId(evaluation.submissionId) }}</code></dd></div>
              <div><dt>源 Release</dt><dd><code class="lw-mono">{{ shortId(evaluation.sourceReleaseId) }}</code></dd></div>
              <div><dt>目标 Release</dt><dd><code class="lw-mono">{{ shortId(evaluation.targetReleaseId) }}</code></dd></div>
              <div v-if="evaluation.resourceId"><dt>资源 ID</dt><dd><code class="lw-mono">{{ shortId(evaluation.resourceId) }}</code></dd></div>
              <div v-if="evaluation.diagnosticCode"><dt>诊断码</dt><dd><code class="lw-mono">{{ evaluation.diagnosticCode }}</code></dd></div>
              <div><dt>创建时间</dt><dd>{{ formatTimestamp(evaluation.createdAt) }}</dd></div>
            </dl>
            <div class="lw-actions">
              <button v-if="!archived && !cancelling && ['accepted', 'queued', 'running'].includes(evaluation.status)" type="button" class="danger-button" data-testid="evaluation-cancel" @click="cancelOpen = true">取消评测</button>
              <button v-if="!archived && canRegrade && !evaluationInFlight(evaluation.status)" type="button" class="text-button" data-testid="evaluation-regrade-open" @click="openRegrade">重评</button>
              <p v-else-if="!experimentId && !evaluationInFlight(evaluation.status)" class="lw-hint">教师或助教如需复核、调分或重评，请从实验的「提交与评测」打开本次评测。</p>
            </div>
          </section>

          <GradeAdjustmentPanel
            v-if="canRegrade && !archived && sourceVersion && (evaluation.status === 'manual_review' || evaluation.status === 'manually_graded' || (evaluation.status === 'valid' && !invalidEvidence && evaluation.result))"
            :key="evaluation.id"
            :experiment-id="experimentId"
            :evaluation="evaluation"
            :immediate="sourceVersion.snapshot.gradeVisibility === 'immediate'"
            @saved="adjusted"
            @denied="denied"
          />

          <section v-if="evaluation.result && !invalidEvidence" class="md-card lw-card" aria-labelledby="eval-result-title">
            <h2 id="eval-result-title">评测结果</h2>
            <div class="evaluation-verdict" data-testid="evaluation-verdict">
              <span class="lw-field-label">判定</span>
              <GcpStatusPill :state="evaluation.result.verdict" :label="VERDICT_LABEL[evaluation.result.verdict] ?? evaluation.result.verdict" :tone="verdictTone(evaluation.result.verdict)" />
              <span class="evaluation-score" data-testid="evaluation-score">自动评测得分：{{ scoreText(evaluation.result.score) }}，调分后的总分以成绩册为准。</span>
            </div>
            <p v-if="evaluation.result.feedback" class="evaluation-feedback" data-testid="evaluation-feedback">{{ evaluation.result.feedback }}</p>

            <h3>测试点</h3>
            <DataTable v-if="evaluation.result.tests.length" :columns="testColumns" :rows="evaluation.result.tests" aria-label="测试点">
              <template #name="{ row }"><code class="lw-mono">{{ row.name }}</code></template>
              <template #status="{ row }">
                <GcpStatusPill :state="row.status" :label="TEST_STATUS_LABEL[row.status] ?? row.status" size="sm" />
              </template>
              <template #feedback="{ row }">{{ row.feedback ?? '—' }}</template>
            </DataTable>
            <p v-else class="lw-hint">没有测试点记录。</p>

            <template v-if="evaluation.result.artifacts.length">
              <h3>证据文件</h3>
              <ul class="evaluation-artifacts">
                <li v-for="artifact in evaluation.result.artifacts" :key="artifact.path">
                  <code class="lw-mono">{{ artifact.path }}</code>
                  <span class="lw-hint">{{ artifact.mediaType }}</span>
                </li>
              </ul>
            </template>
          </section>
          <section v-else-if="!invalidEvidence" class="md-card lw-card">
            <p class="lw-hint">{{ evaluationInFlight(evaluation.status) ? '评测尚未结束，进度将自动刷新。' : evaluationHint(evaluation.status) || '暂时没有可见的评测结果，请刷新或联系教师。' }}</p>
          </section>
        </div>
      </template>
    </AsyncStateView>

    <FormDialog :open="regradeOpen" title="重新评测" :busy="regradeBusy" @close="regradeOpen = false">
      <p class="lw-hint">重评由教师或助教触发，不占用学生的评测次数。可按需指定目标 Release。</p>
      <label class="lw-field">
        <span class="lw-field-label">重评版本</span>
        <select v-model="regradeForm.targetReleaseId" class="text-input" data-testid="regrade-target">
          <option value="">原提交版本</option>
          <option v-for="release in releases" :key="release.id" :value="release.id">v{{ release.version }} · {{ release.snapshot.title }}</option>
        </select>
      </label>
      <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" :retryable="false" />
      <template #actions>
        <button type="button" class="text-button" @click="regradeOpen = false">取消</button>
        <button type="button" class="filled-button" :disabled="regradeBusy" data-testid="regrade-submit" @click="runRegrade">重评</button>
      </template>
    </FormDialog>

    <ConfirmDialog
      :open="cancelOpen"
      title="取消评测"
      description="取消后这次评测不再产生结果，已排队或运行中的评测会被中止。"
      confirm-text="取消评测"
      severity="warning"
      @confirm="runCancel"
      @cancel="cancelOpen = false"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, onScopeDispose, ref, watch } from 'vue'
import { RouterLink, useRoute, useRouter } from 'vue-router'
import { experimentCancelEvaluation, experimentGet, experimentGetCourse, experimentGetEvaluation, experimentGradebook, experimentListReleases, experimentRegrade, getPlatformProject } from '@labweaver/client-sdk'
import GradeAdjustmentPanel from './components/GradeAdjustmentPanel.vue'
import { useCollection } from './teaching'
import type { Evaluation, Release, Verdict } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { collectCursorPages } from '@/utils/cursorPagination'
import { canMutate } from '@/utils/projectAccess'
import { useCourseRole } from './useCourseRole'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { EVALUATION_STATUS_LABEL, TEST_STATUS_LABEL, VERDICT_LABEL, evaluationHint, evaluationInFlight, isInvalidEvidence, scoreText } from './labels'

const route = useRoute()
const evaluationId = computed(() => (typeof route.params.evaluationId === 'string' ? route.params.evaluationId : null))
const router = useRouter()
const courseId = ref<string | null>(null)
const { canReview, roleState, load: loadRole, reset: resetRole, onScopeChanged } = useCourseRole(() => courseId.value)
const releases = ref<Release[]>([])
const canRegrade = ref(false)
const archived = ref(false)
const cancelling = ref(false)

const evaluationState = ref<AsyncState<Evaluation>>({ kind: 'idle' })
const actionDiagnostic = ref<(DiagnosticViewModel & { severity?: 'error' | 'warning' | 'info' }) | null>(null)
const regradeOpen = ref(false)
const regradeBusy = ref(false)
const regradeForm = ref({ targetReleaseId: '' })
const cancelOpen = ref(false)

const evaluation = computed(() => (evaluationState.value.kind === 'success' ? evaluationState.value.data : null))
const experimentId = computed(() => evaluation.value?.experimentId ?? '')
const sourceVersion = computed(() => releases.value.find(r => r.id === evaluation.value?.sourceReleaseId))
const { state: grades, items, load: loadGrades, reset: resetGrades } = useCollection(cursor => experimentGradebook({ path: { id: experimentId.value }, query: { limit: 100, cursor } }), 'GRADEBOOK_FAILED', '人工成绩')
const currentGrade = computed(() => items.value.find(g => g.attemptId === evaluation.value?.id))
const polling = computed(() => !!evaluation.value && evaluationInFlight(evaluation.value.status))
useVisiblePolling(load, polling, 2000, 8000)
let generation = 0
onScopeDispose(() => { generation++; evaluationState.value = { kind: 'idle' } })
const invalidEvidence = computed(() => {
  const current = evaluation.value
  return current ? isInvalidEvidence(current.diagnosticCode, current.status) : false
})

const testColumns: DataTableColumn[] = [
  { key: 'name', title: '测试点' },
  { key: 'status', title: '结果' },
  { key: 'feedback', title: '反馈' },
]

function verdictTone(verdict: Verdict): 'success' | 'running' | 'warning' | 'error' | 'neutral' {
  switch (verdict) {
    case 'accepted':
      return 'success'
    case 'partial':
      return 'warning'
    case 'wrong_answer':
    case 'runtime_error':
      return 'error'
    default:
      return 'neutral'
  }
}

async function load() {
  const id = evaluationId.value
  if (!id) {
    evaluationState.value = { kind: 'error', diagnostic: makeDiagnostic('EVALUATION_ID_MISSING', '缺少评测 ID。', false) }
    return
  }
  const current = ++generation
  if (!evaluation.value) evaluationState.value = { kind: 'loading', message: '加载评测…' }
  const result = await experimentGetEvaluation({ path: { id } })
  if (current !== generation) return
  if (result.error) {
    canRegrade.value = regradeOpen.value = cancelOpen.value = false
    releases.value = []
    resetRole()
    evaluationState.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'EVALUATION_LOAD_FAILED', '加载评测失败。') }
    return
  }
  evaluationState.value = { kind: 'success', data: result.data }
  if (!evaluationInFlight(result.data.status) && cancelling.value) {
    actionDiagnostic.value = null
    cancelling.value = false
  }
}

// A global teacher role is not proof of being staff on this submission.
async function loadPermissions() {
  const id = experimentId.value
  const attempt = evaluationId.value
  if (!id || !evaluation.value) return
  try {
    const [experiment, page] = await Promise.all([
      experimentGet({ path: { id } }),
      collectCursorPages(cursor => experimentListReleases({ path: { id }, query: { limit: 100, cursor } })),
    ])
    if (attempt !== evaluationId.value || id !== experimentId.value) return
    if (experiment.error) throw experiment.error
    if (!page.items.some(r => r.id === evaluation.value?.sourceReleaseId)) return
    releases.value = page.items
    courseId.value = experiment.data.courseId ?? null
    if (courseId.value) {
      const [course] = await Promise.all([experimentGetCourse({ path: { id: courseId.value } }), loadRole()])
      if (attempt !== evaluationId.value || id !== experimentId.value) return
      if (course.error) throw course.error
      if (roleState.value.kind === 'error') {
        actionDiagnostic.value = roleState.value.diagnostic
        return
      }
      archived.value = !!course.data.archivedAt
      canRegrade.value = canReview.value
    } else {
      const project = await getPlatformProject({ path: { id: experiment.data.projectId } })
      if (attempt !== evaluationId.value || id !== experimentId.value) return
      if (project.error) throw project.error
      canRegrade.value = canMutate(project.data.effectiveRole)
    }
  } catch (error) {
    if (attempt !== evaluationId.value || id !== experimentId.value) return
    actionDiagnostic.value = diagnosticFromError(error, 'EVALUATION_PERMISSION_FAILED', '无法确认课程权限，请从实验重新进入。')
  }
}

function openRegrade() {
  actionDiagnostic.value = null
  regradeForm.value = { targetReleaseId: '' }
  regradeOpen.value = true
}
async function runRegrade() {
  const id = evaluationId.value
  if (!id) return
  regradeBusy.value = true
  try {
    const result = await experimentRegrade({
      path: { id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { targetReleaseId: regradeForm.value.targetReleaseId.trim() || null },
    })
    if (result.error) {
      const diagnostic = diagnosticFromError(result.error, 'EVALUATION_REGRADE_FAILED', '重评失败。')
      if (diagnostic.status === 403 || diagnostic.status === 404) await reload()
      actionDiagnostic.value = diagnostic
      return
    }
    regradeOpen.value = false
    await router.push({ path: `/experiments/evaluations/${result.data.objectId}`, query: { experimentId: experimentId.value } })
  } finally {
    regradeBusy.value = false
  }
}
async function runCancel() {
  const id = evaluationId.value
  cancelOpen.value = false
  if (!id) return
  cancelling.value = true
  const result = await experimentCancelEvaluation({ path: { id }, headers: { 'Idempotency-Key': idempotencyKey() } })
  if (id !== evaluationId.value) return
  if (result.error) {
    cancelling.value = false
    const diagnostic = diagnosticFromError(result.error, 'EVALUATION_CANCEL_FAILED', '取消评测失败。')
    if (diagnostic.status === 403 || diagnostic.status === 404) await reload()
    actionDiagnostic.value = diagnostic
    return
  }
  actionDiagnostic.value = { ...makeDiagnostic('EVALUATION_CANCEL_ACCEPTED', '已请求取消，正在确认最终状态。', false), retryable: false, severity: 'info' }
  await load()
}

async function adjusted(message: string) {
  const id = evaluationId.value
  await reload()
  if (id === evaluationId.value) actionDiagnostic.value = { ...makeDiagnostic('GRADE_ADJUSTED', message), severity: 'info' }
}
async function denied(diagnostic: DiagnosticViewModel) {
  const id = evaluationId.value
  await reload()
  if (id === evaluationId.value) actionDiagnostic.value = diagnostic
}
async function reload() {
  resetGrades()
  resetRole()
  courseId.value = null
  releases.value = []
  evaluationState.value = { kind: 'idle' }
  canRegrade.value = cancelling.value = archived.value = regradeOpen.value = cancelOpen.value = false
  actionDiagnostic.value = null
  await load()
  await loadPermissions()
  if (sourceVersion.value && evaluation.value?.status === 'manually_graded') await loadGrades()
}
onScopeChanged(reload)
watch(evaluationId, reload, { immediate: true })
</script>

<style scoped>
.evaluation-detail { display: grid; gap: var(--space-4); }
.evaluation-invalid { border-left: 4px solid var(--md-sys-color-error); }
.evaluation-invalid h2 { font: var(--md-sys-title-medium); }
.section-header { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-3); margin-bottom: var(--space-3); }
.section-header h2 { font: var(--md-sys-title-medium); margin-right: auto; }
.evaluation-overview { display: grid; grid-template-columns: repeat(auto-fill, minmax(220px, 1fr)); gap: var(--space-3); }
.evaluation-overview dt { font: var(--md-sys-label-medium); color: var(--md-sys-color-on-surface-variant); }
.evaluation-overview dd { margin: 0; font: var(--md-sys-body-medium); }
.evaluation-verdict { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-3); margin-bottom: var(--space-3); }
.evaluation-score { font: var(--md-sys-title-small); }
.evaluation-feedback { font: var(--md-sys-body-medium); }
.evaluation-artifacts { display: grid; gap: var(--space-1); list-style: none; }
.evaluation-artifacts li { display: flex; gap: var(--space-2); align-items: center; }
h3 { font: var(--md-sys-title-small); margin-top: var(--space-3); }
</style>