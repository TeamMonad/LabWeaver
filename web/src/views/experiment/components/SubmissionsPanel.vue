<template>
  <section class="md-card lw-card" aria-labelledby="submissions-title">
    <div class="lw-actions">
      <h2 id="submissions-title">提交与评测</h2>
      <button type="button" class="text-button small" :disabled="loading" @click="load">刷新记录</button>
      <button v-if="!staff && !archived && releases.length" type="button" class="outlined-button small" @click="emit('work')">前往我的作业</button>
    </div>
    <p v-if="summary" role="status" data-testid="evaluation-progress">{{ summary }}</p>
    <p v-if="!staff && myGrade?.released && !myGrade.pending && myGrade.score">本次作业总分：{{ scoreText(myGrade.score) }}（包含人工分）</p>
    <DiagnosticBanner v-if="!staff && grades.kind === 'error'" :diagnostic="grades.diagnostic" @retry="emit('grades')" />
    <DiagnosticBanner v-if="diagnostic" :diagnostic="diagnostic" @retry="load" />
    <AsyncStateView :state="state" empty-text="还没有提交记录。" @retry="load">
      <template #success="{ data }">
        <DataTable :columns="columns" :rows="data" aria-label="提交记录" interactive @row-click="open">
          <template #createdAt="{ row }">
            <button type="button" class="text-button" :data-testid="`submission-open-${row.id}`" @click.stop="open(row)">{{ formatTimestamp(row.createdAt) }} · 详情</button>
          </template>
          <template #status="{ row }">
            {{ SUBMISSION_STATUS_LABEL[row.status] ?? row.status }} · {{ row.late ? '迟交' : '准时' }}
            <p v-if="row.status === 'freeze_failed'" class="lw-form-error">请检查已保存的文件及所选资源，修正后重新提交。</p>
          </template>
          <template #manifest="{ row }">{{ row.manifest.length }} 个文件</template>
          <template #evaluation="{ row }">
            {{ latestText(row) }}
          </template>
        </DataTable>
      </template>
    </AsyncStateView>
    <SubmissionDetailDialog v-if="selected" open :submission="selected" :is-staff="staff" :archived="archived" :experiment-id="experimentId" :releases="releases" :attempts="attempts.get(selected.id) ?? []" @close="selectedId = ''" @resolved="load" />
  </section>
</template>
<script setup lang="ts">
import { computed, onMounted, onScopeDispose, ref, shallowRef } from 'vue'
import { useRoute } from 'vue-router'
import { experimentListEvaluations, experimentListSubmissions, type Evaluation, type Grade, type Release, type Submission } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { readCursorPage } from '@/utils/cursorPagination'
import { formatTimestamp } from '@/utils/format'
import { EVALUATION_STATUS_LABEL, SUBMISSION_STATUS_LABEL, VERDICT_LABEL, evaluationHint, evaluationInFlight, isInvalidEvidence, scoreText } from '../labels'
import { useCollection, watchCourseDenial } from '../teaching'
import SubmissionDetailDialog from './SubmissionDetailDialog.vue'

const props = defineProps<{ experimentId: string; staff: boolean; archived: boolean; releases: Release[]; grades: AsyncState<Grade[]> }>()
const emit = defineEmits<{ work: []; grades: [] }>()
const route = useRoute()
const highlighted = typeof route.query.submission === 'string' ? route.query.submission : ''
const columns = [{ key: 'createdAt', title: '提交时间' }, { key: 'status', title: '提交状态' }, { key: 'manifest', title: '冻结文件' }, { key: 'evaluation', title: '最近评测' }]
const { state, items, refresh: loadSubmissions } = useCollection(cursor => experimentListSubmissions({ path: { id: props.experimentId }, query: { limit: 100, cursor } }), 'SUBMISSIONS_FAILED', '提交记录')
const attempts = shallowRef(new Map<string, Evaluation[]>())
const selectedId = ref('')
const selected = computed(() => items.value.find(s => s.id === selectedId.value))
const diagnostic = ref<DiagnosticViewModel | null>(null)
watchCourseDenial(() => diagnostic.value, () => state.value.kind === 'error' ? state.value.diagnostic : null)
const loading = ref(false)
const watching = ref(false)
const focus = computed(() => highlighted ? items.value.find(s => s.id === highlighted) : items.value[0])
const myGrade = computed(() => props.grades.kind === 'success' && focus.value
  ? props.grades.data.find(grade => grade.submissionId === focus.value?.id) : undefined)
const summary = computed(() => {
  const submission = focus.value
  if (!submission) return ''
  const attempt = latest(submission)
  const state = SUBMISSION_STATUS_LABEL[submission.status] ?? submission.status
  return `${highlighted ? '本次' : '最近'}提交：${state}${attempt ? ` · ${evaluationText(attempt)}` : ''}`
})
let disposed = false
onScopeDispose(() => { disposed = true; watching.value = false })
useVisiblePolling(() => refresh(true), watching, 2000, 8000)
function open(submission: Submission) { selectedId.value = submission.id }
function latest(submission: Submission) { return attempts.value.get(submission.id)?.[0] }
function latestText(submission: Submission) {
  const item = latest(submission)
  if (!item) return '暂无记录'
  const hint = item.result || isInvalidEvidence(item.diagnosticCode, item.status) ? '' : evaluationHint(item.status)
  return hint || evaluationText(item)
}
function evaluationText(item: Evaluation) {
  if (item.status === 'manually_graded') return EVALUATION_STATUS_LABEL[item.status]
  if (isInvalidEvidence(item.diagnosticCode, item.status)) return '证据无效，转人工复核'
  const label = EVALUATION_STATUS_LABEL[item.status] ?? item.status
  return item.result ? `${label} · ${VERDICT_LABEL[item.result.verdict]} · ${scoreText(item.result.score)}` : label
}
function load() { return refresh(false) }
async function refresh(poll: boolean) {
  if (loading.value || disposed) return
  loading.value = true
  diagnostic.value = null
  try {
    if (!poll || items.value.some(s => s.status === 'freezing')) await loadSubmissions()
    if (disposed || state.value.kind === 'error') {
      watching.value = false
      return
    }
    const active = items.value.filter(s => s.status === 'frozen' && (!poll || !latest(s) || attempts.value.get(s.id)?.some(e => evaluationInFlight(e.status))))
    if (active.length) {
      const ids = new Set(active.map(s => s.id))
      const updated = new Map<string, Evaluation[]>()
      // The API is global, newest first. During polling only revisit pages up to
      // the last still-running attempt; do not reread unrelated history.
      const outstanding = new Set(active.flatMap(s => (attempts.value.get(s.id) ?? []).filter(e => evaluationInFlight(e.status)).map(e => e.id)))
      const seen = new Set<string>()
      let cursor: string | undefined
      do {
        const page = await readCursorPage(cursor => experimentListEvaluations({ query: { limit: 200, cursor } }), cursor, seen)
        if (disposed) return
        for (const item of page.items) {
          if (!ids.has(item.submissionId)) continue
          outstanding.delete(item.id)
          const rows = updated.get(item.submissionId)
          if (rows) rows.push(item)
          else updated.set(item.submissionId, [item])
        }
        cursor = page.nextCursor ?? undefined
      } while (cursor && (!poll || outstanding.size || updated.size < ids.size))
      if (poll) {
        for (const [id, previous] of attempts.value) {
          const rows = updated.get(id)
          if (!rows) updated.set(id, previous)
          else {
            const refreshed = new Set(rows.map(row => row.id))
            for (const old of previous) if (!refreshed.has(old.id)) rows.push(old)
          }
        }
      }
      attempts.value = updated
    }
    watching.value = items.value.some(s => s.status === 'freezing' || (s.status === 'frozen' && (!latest(s) || attempts.value.get(s.id)?.some(e => evaluationInFlight(e.status)))))
    if (!props.staff && active.length) emit('grades')
    if (highlighted && !items.value.some(s => s.id === highlighted)) diagnostic.value = makeDiagnostic('SUBMISSION_UNAVAILABLE', '尚未找到本次提交，请刷新记录或联系教师确认。', true)
  } catch (error) {
    watching.value = false
    diagnostic.value = diagnosticFromError(error, 'EVALUATION_LIST_FAILED', '评测进度读取失败，请刷新记录。')
  } finally { loading.value = false }
}
onMounted(load)
</script>
<style scoped>
h2 { margin-inline-end: auto; }
.lw-hint { min-inline-size: 12rem; }
</style>
