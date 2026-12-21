<template>
  <section class="md-card lw-card" aria-labelledby="gradebook-title">
    <div class="lw-actions">
      <h2 id="gradebook-title">{{ staff ? '成绩册' : '我的成绩' }}</h2>
      <button type="button" class="text-button small" :disabled="loading" @click="emit('reload')">刷新成绩</button>
      <button v-if="staff && course" type="button" class="outlined-button small" :disabled="exporting" data-testid="gradebook-export" @click="exportGradebook">导出 CSV</button>
      <button v-if="canPublish" type="button" class="filled-button small" :disabled="releasing || saving" data-testid="gradebook-release" @click="confirm = true">发布成绩</button>
    </div>
    <p v-if="teacher && !archived && !loading && !canPublish && state.kind !== 'error'" class="lw-hint">{{ immediate ? '本实验的成绩在评测完成后立即可见，无需另行发布。' : published ? '成绩已发布。' : '暂无可发布的成绩。请先发布实验版本，等待学生提交并完成有效评测。' }}</p>
    <p v-if="staff" class="lw-hint">总分已包含人工分。评分项以本次评测实际使用的版本为准；只填写需新增或修改的分数。</p>
    <p v-if="staff && grades.length" class="grade-summary" role="status" data-testid="gradebook-summary">
      共 {{ grades.length }} 份作业 · 已发布 {{ publishedCount }} 份 · 待评 {{ pendingCount }} 份 · 未发布 {{ Math.max(0, grades.length - publishedCount - pendingCount) }} 份
    </p>
    <p v-if="notice" role="status">{{ notice }}</p>
    <DiagnosticBanner v-if="diagnostic" :diagnostic="diagnostic" :retryable="false" />
    <DiagnosticBanner v-if="evaluationError" :diagnostic="evaluationError" @retry="loadAttempts" />
    <AsyncStateView :state="state" empty-text="还没有成绩。" @retry="emit('reload')">
      <template #success="{ data }">
        <article v-for="grade in data" :key="grade.assignmentId" class="grade-row" :data-testid="`gradebook-row-${grade.assignmentId}`">
          <div class="lw-actions">
            <h3>作业 {{ shortId(grade.assignmentId) }}</h3>
            <RouterLink v-if="grade.attemptId" :to="{ path: `/experiments/evaluations/${grade.attemptId}`, query: { experimentId } }">查看评测 {{ shortId(grade.attemptId) }}</RouterLink>
            <span v-if="grade.pending">待评</span>
            <span v-else-if="!staff && !grade.released">成绩未发布，请在教师发布后刷新。</span>
            <template v-else>
              <strong data-testid="gradebook-total">总分：{{ gradeTotalText(grade) }}</strong>
              <span>其中人工评分项：{{ grade.manual ?? '—' }}</span>
              <span v-if="grade.adjustmentId">含人工复核或调分</span>
              <span v-if="staff">{{ grade.released ? '已发布' : '未发布' }}</span>
            </template>
          </div>
          <form v-if="staff && !archived && grade.attemptId && !grade.pending && rubric(grade).length" class="lw-form-row" method="post" :aria-label="`作业 ${shortId(grade.assignmentId)} 人工评分`" @submit.prevent="save(grade)">
            <label v-for="item in rubric(grade)" :key="item.id" class="lw-field">
              <span class="lw-field-label">{{ item.label }}（满分 {{ item.max }}）</span>
              <input v-model.trim="draft[`${grade.attemptId}:${item.id}`]" class="text-input" inputmode="decimal" :name="item.id" :disabled="saving" :data-testid="`rubric-score-${grade.attemptId}-${item.id}`" />
            </label>
            <button type="submit" class="text-button small" :disabled="saving || releasing" :data-testid="`rubric-save-${grade.assignmentId}`">保存评分项</button>
          </form>
        </article>
      </template>
    </AsyncStateView>
    <ConfirmDialog :open="confirm" title="发布成绩" description="发布后学生将看到本次实验的成绩。请确认人工评分项已填写并保存，此操作不可撤销。" confirm-text="发布成绩" severity="warning" @confirm="publish" @cancel="confirm = false" />
  </section>
</template>
<script setup lang="ts">
import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { RouterLink } from 'vue-router'
import { experimentExportGradebook, experimentListEvaluations, experimentReleaseGrades, experimentSetRubricScores, type Grade, type Release } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { csvRequest, downloadCsvBytes } from '@/utils/csvDownload'
import { readCursorPage } from '@/utils/cursorPagination'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { gradeTotalText } from '../labels'
import { scorePattern, watchCourseDenial } from '../teaching'

const props = defineProps<{ experimentId: string; staff: boolean; teacher: boolean; archived: boolean; course: boolean; releases: Release[]; state: AsyncState<Grade[]> }>()
const emit = defineEmits<{ reload: [] }>()
const confirm = ref(false)
const releasing = ref(false)
const exporting = ref(false)
const saving = ref(false)
const notice = ref('')
const draft = ref<Record<string, string>>({})
const diagnostic = ref<DiagnosticViewModel | null>(null)
const evaluationError = ref<DiagnosticViewModel | null>(null)
watchCourseDenial(() => diagnostic.value, () => evaluationError.value, () => props.state.kind === 'error' ? props.state.diagnostic : null)
let disposed = false
onScopeDispose(() => { disposed = true })
const attempts = shallowRef(new Map<string, Release>())
const loading = computed(() => props.state.kind === 'loading' || props.state.kind === 'idle')
const grades = computed(() => props.state.kind === 'success' ? props.state.data : [])
const publishedCount = computed(() => grades.value.filter(g => g.released).length)
const pendingCount = computed(() => grades.value.filter(g => g.pending).length)
const published = computed(() => grades.value.length > 0 && grades.value.every(g => g.released))
const immediate = computed(() => props.releases.length > 0 && props.releases.every(r => r.snapshot.gradeVisibility === 'immediate'))
const canPublish = computed(() => props.teacher && !props.archived && props.releases.some(r => r.snapshot.gradeVisibility !== 'immediate')
  && grades.value.some(g => !g.released && !g.pending && g.attemptId && g.score))
function rubric(grade: Grade) { return attempts.value.get(grade.attemptId ?? '')?.snapshot.rubric ?? [] }
async function loadAttempts() {
  if (!props.staff || props.archived || !props.releases.some(r => r.snapshot.rubric?.length)) return
  const pending = new Set(grades.value.flatMap(g => g.attemptId && !g.pending && !attempts.value.has(g.attemptId) ? [g.attemptId] : []))
  if (!pending.size) return
  evaluationError.value = null
  try {
    const matched = new Map(attempts.value)
    const seen = new Set<string>()
    let cursor: string | undefined
    do {
      const page = await readCursorPage(cursor => experimentListEvaluations({ query: { limit: 200, cursor } }), cursor, seen)
      for (const evaluation of page.items) {
        if (!pending.delete(evaluation.id)) continue
        const release = props.releases.find(r => r.id === evaluation.targetReleaseId)
        if (release && ['valid', 'manually_graded'].includes(evaluation.status)) matched.set(evaluation.id, release)
      }
      cursor = page.nextCursor ?? undefined
    } while (cursor && pending.size)
    attempts.value = matched
    if (pending.size) evaluationError.value = makeDiagnostic('GRADE_ATTEMPT_MISSING', '部分评测记录不可见，无法确认对应评分项，请刷新成绩。', true)
  } catch (error) {
    evaluationError.value = diagnosticFromError(error, 'GRADE_ATTEMPT_FAILED', '读取评测版本失败，暂时无法填写评分项。')
  }
}
watch(grades, loadAttempts, { immediate: true })
async function save(grade: Grade) {
  if (saving.value || !grade.attemptId) return
  const items = []
  for (const item of rubric(grade)) {
    const score = draft.value[`${grade.attemptId}:${item.id}`]
    if (!score) continue
    if (!scorePattern.test(score) || Number(score) > Number(item.max)) {
      diagnostic.value = makeDiagnostic('EXPERIMENT_RUBRIC_INVALID', `「${item.label}」请输入 0 至 ${item.max} 之间的分数，最多六位小数。`)
      return
    }
    items.push({ rubricItemId: item.id, score })
  }
  if (!items.length) {
    diagnostic.value = makeDiagnostic('EXPERIMENT_RUBRIC_EMPTY', '请至少填写一项分数。')
    return
  }
  saving.value = true
  diagnostic.value = null
  notice.value = ''
  try {
    const result = await experimentSetRubricScores({ path: { id: props.experimentId }, headers: { 'Idempotency-Key': idempotencyKey() }, body: { attemptId: grade.attemptId, items } })
    if (result.error) {
      diagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_RUBRIC_FAILED', '保存评分项失败。')
      return
    }
    for (const item of items) delete draft.value[`${grade.attemptId}:${item.rubricItemId}`]
    notice.value = `人工评分已保存（合计 ${result.data.manual}）。`
    emit('reload')
  } finally { saving.value = false }
}
async function publish() {
  confirm.value = false
  if (!canPublish.value || releasing.value) return
  if (Object.values(draft.value).some(Boolean)) {
    diagnostic.value = makeDiagnostic('UNSAVED_SCORES', '请先保存或清空尚未提交的人工评分项。')
    return
  }
  releasing.value = true
  diagnostic.value = null
  try {
    const result = await experimentReleaseGrades({ path: { id: props.experimentId }, headers: { 'Idempotency-Key': idempotencyKey() } })
    if (result.error) {
      diagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_RELEASE_FAILED', '发布成绩失败。')
      return
    }
    notice.value = `成绩已于 ${formatTimestamp(result.data.releasedAt)} 发布。`
    emit('reload')
  } finally { releasing.value = false }
}
async function exportGradebook() {
  if (exporting.value || !props.staff || !props.course) return
  const id = props.experimentId
  exporting.value = true
  diagnostic.value = null
  try {
    const result = await experimentExportGradebook({ path: { id }, ...csvRequest })
    if (disposed || id !== props.experimentId || !props.staff || !props.course) return
    if (result.error !== undefined) {
      diagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_EXPORT_FAILED', '导出成绩册失败。')
    } else if (!downloadCsvBytes(result.data, result.headers['content-type'], `gradebook-${id}.csv`)) {
      diagnostic.value = makeDiagnostic('EXPERIMENT_EXPORT_INVALID', '平台没有返回 CSV 内容，请刷新成绩后重试。')
    }
  } finally { exporting.value = false }
}
</script>
<style scoped>
h2, h3 { margin-inline-end: auto; }
.grade-summary { padding: var(--space-2) var(--space-3); border-radius: var(--md-sys-shape-small); background: var(--md-sys-color-surface-container-low); color: var(--md-sys-color-on-surface); font: var(--md-sys-body-small); }
.grade-row { display: grid; gap: var(--space-3); padding-block: var(--space-3); border-block-start: 1px solid var(--md-sys-color-outline-variant); }
</style>
