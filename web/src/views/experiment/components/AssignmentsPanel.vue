<template>
  <section class="md-card lw-card" aria-labelledby="assignments-title">
    <div class="lw-actions">
      <h2 id="assignments-title">{{ staff ? '作业管理' : '我的作业' }}</h2>
      <button type="button" class="text-button small" :disabled="state.kind === 'loading' || resetting" @click="diagnostic = null; refresh()">刷新作业</button>
    </div>
    <DiagnosticBanner v-if="diagnostic" :diagnostic="diagnostic" :retryable="false" />
    <p v-if="operation" role="status">操作已受理，正在核对工作区进度。请勿重复提交。</p>
    <template v-if="!staff && current">
      <label v-if="releases.length > 1" class="lw-field">
        <span class="lw-field-label">选择实验版本</span>
        <select v-model="versionId" class="text-input" data-testid="assignment-version" @change="chooseVersion">
          <option v-for="release in releases" :key="release.id" :value="release.id">v{{ release.version }} · {{ release.snapshot.title }}</option>
        </select>
      </label>
      <h3>v{{ current.version }} · {{ current.snapshot.title }}</h3>
      <p class="lw-pre">{{ current.snapshot.instructions }}</p>
      <p class="lw-hint">{{ ASSIGNMENT_MODE_LABEL[current.snapshot.assignmentMode] }}作业 · {{ formatTimestamp(current.snapshot.opensAt) }} 开放 · {{ formatTimestamp(current.snapshot.dueAt) }} 截止<span v-if="current.snapshot.lateUntil"> · 可迟交至 {{ formatTimestamp(current.snapshot.lateUntil) }}</span></p>
      <p class="lw-hint">提交 {{ current.snapshot.grader.inputPaths.join('、') }} · {{ current.snapshot.evalLimit ? `最多评测 ${current.snapshot.evalLimit} 次` : '评测次数不限' }} · {{ GRADE_VISIBILITY_LABEL[current.snapshot.gradeVisibility ?? 'after_release'] }}</p>
    </template>
    <section v-if="!staff" class="student-grade" aria-labelledby="student-grade-title" data-testid="student-grade-summary">
      <div class="lw-actions">
        <h3 id="student-grade-title">我的成绩与评测</h3>
        <button type="button" class="text-button small" :disabled="grades.kind === 'loading'" data-testid="student-grade-refresh" @click="emit('grades')">刷新成绩状态</button>
      </div>
      <p role="status" data-testid="student-grade-status">{{ gradeStatus }}</p>
      <DiagnosticBanner v-if="grades.kind === 'error'" :diagnostic="grades.diagnostic" @retry="emit('grades')" />
      <p v-if="otherVersionHint" class="lw-hint" data-testid="student-grade-other-version">
        {{ otherVersionHint }}
        <button v-if="!mine.length" type="button" class="text-button small" @click="showOtherVersion">查看该版本作业</button>
      </p>
      <div class="lw-actions">
        <button type="button" class="outlined-button small" data-testid="student-gradebook-open" @click="emit('open-gradebook')">查看我的成绩</button>
        <button type="button" class="outlined-button small" data-testid="student-submissions-open" @click="emit('open-submissions')">查看提交与评测</button>
      </div>
    </section>
    <div v-if="!archived && current && (staff || !existing) && (state.kind === 'success' || state.kind === 'empty')" class="lw-actions">
      <button type="button" class="filled-button" data-testid="assignment-create-open" @click="open = true">{{ staff ? '创建作业' : '开始作业' }}</button>
    </div>
    <AsyncStateView :state="state" empty-text="还没有作业。" @retry="load">
      <template #success>
        <DataTable v-if="staff" :columns="columns" :rows="items" aria-label="作业列表">
          <template #id="{ row }"><code>{{ shortId(row.id) }}</code></template>
          <template #releaseId="{ row }">{{ releaseName(row.releaseId) }}</template>
          <template #status="{ row }">{{ row.preview ? '预览 · ' : '' }}{{ assignmentProgress(row) }}</template>
          <template #actions="{ row }">
            <RouterLink v-if="!archived && !experiment.courseId && !row.preview && row.workspaceId && row.status === 'ready'" :to="workspaceLink(row.id)">进入工作区编辑与提交</RouterLink>
            <span v-if="row.status === 'workspace_stopped'" class="lw-hint">可让学生启动原工作区，不必重置。</span>
            <span v-if="row.status === 'workspace_deleted'" class="lw-hint">历史提交与成绩仍保留，按需重建。</span>
            <button
              v-if="mayReset(row)"
              type="button"
              class="danger-button small"
              :disabled="!!operation || resetting"
              :data-testid="`assignment-reset-${row.id}`"
              :aria-label="`${assignmentNeedsRebuild(row) ? '重建工作区' : '重置'}：${releaseName(row.releaseId)} · ${shortId(row.id)}`"
              @click="resetTarget = row"
            >{{ assignmentNeedsRebuild(row) ? '重建工作区' : '重置' }}</button>
          </template>
        </DataTable>
        <template v-else>
          <p v-if="!mine.length && otherMine.length" role="status" class="lw-hint" data-testid="assignment-other-version">
            当前版本还没有你的作业。你在其他版本有作业，历史提交与成绩仍保留，
            <button type="button" class="text-button small" @click="showOtherVersion">查看该版本作业</button>
          </p>
          <div v-for="assignment in mine" :key="assignment.id" class="lw-actions work-row">
            <span>{{ formatTimestamp(assignment.createdAt) }}</span>
            <span role="status">{{ assignmentProgress(assignment) }}</span>
            <template v-if="!archived && operation?.objectId !== assignment.id">
              <RouterLink v-if="assignment.workspaceId && assignment.status === 'ready'" class="filled-button" :to="workspaceLink(assignment.id)" data-testid="assignment-workspace">进入工作区编辑与提交</RouterLink>
              <RouterLink
                v-else-if="assignment.workspaceId && assignment.status === 'workspace_stopped'"
                class="outlined-button"
                :to="{ path: `/workspaces/${assignment.workspaceId}`, query: { projectId: assignment.projectId } }"
                data-testid="assignment-stopped"
              >查看工作区详情</RouterLink>
              <span v-if="assignment.status !== 'ready'" class="lw-hint">{{ assignmentWorkspaceHint(assignment.status, groupMode, mayReset(assignment)) }}</span>
              <button
                v-if="mayReset(assignment)"
                class="outlined-button"
                type="button"
                :disabled="!!operation || resetting"
                data-testid="assignment-restore"
                @click="resetTarget = assignment"
              >重建个人工作区</button>
            </template>
          </div>
        </template>
      </template>
    </AsyncStateView>
    <CreateAssignmentDialog v-if="open && current" :experiment="experiment" :releases="releases" :initial="current" :staff="staff" :assistant="assistant" :students="students" @close="open = false" @created="created" />
    <ConfirmDialog
      :open="!!resetTarget"
      :title="rebuild ? '按原版本重建工作区？' : '重置作业环境？'"
      :description="resetDescription"
      :confirm-text="rebuild ? '确认重建工作区' : '确认重置'"
      cancel-text="返回，不操作"
      severity="warning"
      @confirm="runReset"
      @cancel="resetTarget = null"
    />
  </section>
</template>
<script setup lang="ts">
import { computed, onMounted, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { RouterLink, useRouter } from 'vue-router'
import { experimentGetOperation, experimentListAssignments, experimentResetAssignment, type Assignment, type CourseMember, type Experiment, type ExperimentAccepted, type Grade, type Release } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { ASSIGNMENT_MODE_LABEL, assignmentNeedsRebuild, assignmentProgress, assignmentWaiting, assignmentWorkspaceHint, canRestoreAssignment, gradeTotalText, GRADE_VISIBILITY_LABEL, scoreText } from '../labels'
import { useCollection, watchCourseDenial } from '../teaching'
import CreateAssignmentDialog from './CreateAssignmentDialog.vue'

const props = defineProps<{ experiment: Experiment; releases: Release[]; staff: boolean; assistant: boolean; archived: boolean; students: CourseMember[]; grades: AsyncState<Grade[]> }>()
const emit = defineEmits<{ grades: []; 'open-gradebook': []; 'open-submissions': [] }>()
const router = useRouter()
const { state, items, load, refresh: refreshList } = useCollection(cursor => experimentListAssignments({ path: { id: props.experiment.id }, query: { limit: 100, cursor } }), 'EXPERIMENT_ASSIGNMENTS_FAILED', '作业')
const columns = [{ key: 'id', title: '作业编号' }, { key: 'releaseId', title: '版本' }, { key: 'status', title: '状态' }, { key: 'actions', title: '操作' }]
const versionId = ref(props.releases[0]?.id)
const current = computed(() => props.releases.find(r => r.id === versionId.value))
const mine = computed(() => items.value.filter(a => a.releaseId === versionId.value && !a.preview))
const otherMine = computed(() => items.value.filter(a => a.releaseId !== versionId.value && !a.preview))
const versionChosen = ref(false)
function chooseVersion() { versionChosen.value = true }
function showOtherVersion() {
  const other = otherMine.value[0]
  if (!other || !props.releases.some(r => r.id === other.releaseId)) return
  versionChosen.value = true
  versionId.value = other.releaseId
}
// A student who already has work on an older version must land on that version,
// not on the newest release with a misleading "no assignment yet" state. Once
// the student picks a version manually, never override their choice.
watch(() => props.releases, rows => {
  if (!versionChosen.value && !rows.some(r => r.id === versionId.value)) versionId.value = rows[0]?.id
}, { immediate: true })
watch(items, rows => {
  if (props.staff || versionChosen.value) return
  if (rows.some(a => a.releaseId === versionId.value && !a.preview)) return
  const own = rows.find(a => !a.preview && props.releases.some(r => r.id === a.releaseId))
  if (own) versionId.value = own.releaseId
})
const otherVersionHint = computed(() => {
  if (mine.value.length || !otherMine.value.length) return ''
  const release = props.releases.find(r => r.id === otherMine.value[0].releaseId)
  return `你在${release ? `v${release.version}` : '其他版本'}有作业，历史提交与成绩仍保留，无需重新开始。`
})
const gradeStatus = computed(() => {
  if (props.grades.kind === 'error') return '成绩状态暂时无法确认，请刷新成绩状态。'
  const rows = props.grades.kind === 'success' ? props.grades.data : props.grades.kind === 'empty' ? [] : null
  if (!rows) return '正在读取本实验的成绩状态…'
  const target = mine.value[0]
  if (!target) return otherMine.value.length ? '未提交：当前版本还没有你的作业。' : '未提交：还没有本实验作业。'
  const grade = rows.find(g => g.assignmentId === target.id)
  if (!grade) return '已创建作业，成绩状态待确认，请刷新成绩状态。'
  if (grade.pending) {
    return grade.released && grade.score
      ? `新提交正在评测；已发布总分 ${scoreText(grade.score)}。`
      : '已提交，正在评测或等待处理，尚无新的有效成绩。'
  }
  if (!grade.attemptId && !grade.submissionId) return '未提交：已创建作业，尚未提交。'
  if (!grade.released) return '待发布：评测已完成，教师发布成绩后可见。'
  return `已发布：总分 ${gradeTotalText(grade)}（含人工分）。`
})
const existing = computed(() => mine.value.some(a => !['deleted', 'expired'].includes(a.status)))
const open = ref(false)
const groupMode = computed(() => current.value?.snapshot.assignmentMode === 'group')
const resetTarget = shallowRef<Assignment | null>(null)
const rebuild = computed(() => !!resetTarget.value && assignmentNeedsRebuild(resetTarget.value))
const resetDescription = computed(() => {
  const target = resetTarget.value
  if (!target) return ''
  const impact = rebuild.value && !(props.staff && target.status === 'failed' && target.workspaceId)
    ? '平台会按原版本为同一份作业重建工作区，不能找回已删除卷里的文件。'
    : '重置会删除原工作区并重建学生环境，可能中断其他组员。请先导出需要保留的文件。'
  return `${releaseName(target.releaseId)}。${impact}历史提交、评测与成绩保留。不会自动重新提交，也不延长截止时间。`
})
function mayReset(row: Assignment) {
  const individual = !!props.experiment.courseId && current.value?.id === row.releaseId && current.value.snapshot.assignmentMode === 'individual'
  return !props.archived && canRestoreAssignment(row, props.staff, individual)
}
const resetting = ref(false)
const operation = ref<ExperimentAccepted | null>(null)
const diagnostic = ref<DiagnosticViewModel | null>(null)
watchCourseDenial(() => diagnostic.value, () => state.value.kind === 'error' ? state.value.diagnostic : null, () => props.grades.kind === 'error' ? props.grades.diagnostic : null)
const disposed = ref(false)
onScopeDispose(() => { disposed.value = true })
const polling = computed(() => !disposed.value && !diagnostic.value && (!!operation.value || items.value.some(a => assignmentWaiting(a.status))))
useVisiblePolling(refresh, polling, 2000, 8000)
function releaseName(id: string) {
  const release = props.releases.find(r => r.id === id)
  return release ? `v${release.version} · ${release.snapshot.title}` : shortId(id)
}
function workspaceLink(id: string) {
  return `/experiments/experiments/${props.experiment.id}/assignments/${id}`
}
function created(accepted: ExperimentAccepted) {
  open.value = false
  if (!props.staff) {
    void router.push(workspaceLink(accepted.objectId))
    return
  }
  operation.value = accepted
  diagnostic.value = null
  void load()
}
async function refresh() {
  if (disposed.value || resetTarget.value || resetting.value) return
  if (operation.value) {
    const active = operation.value
    const result = await experimentGetOperation({ path: { id: active.operationId } })
    if (disposed.value || operation.value !== active) return
    if (result.error) {
      diagnostic.value = diagnosticFromError(result.error, 'ASSIGNMENT_STATUS_FAILED', '读取作业进度失败，请刷新作业。')
      return
    }
    if (['failed', 'cancelled', 'succeeded'].includes(result.data.status)) {
      if (result.data.status !== 'succeeded') diagnostic.value = diagnosticFromError(result.data.result, 'ASSIGNMENT_FAILED', '作业操作未成功，请检查集群、课程额度和模板。')
      operation.value = null
    }
  }
  if (!disposed.value) await refreshList()
}
async function runReset() {
  const target = resetTarget.value
  resetTarget.value = null
  if (!target || resetting.value || operation.value || disposed.value) return
  const latest = items.value.find(row => row.id === target.id)
  if (!latest || !mayReset(latest) || latest.releaseId !== target.releaseId || latest.workspaceId !== target.workspaceId || latest.status !== target.status) {
    diagnostic.value = diagnosticFromError(null, 'ASSIGNMENT_CHANGED', '作业或权限已变化，请刷新后重新核对。', false)
    return
  }
  resetting.value = true
  diagnostic.value = null
  try {
    const result = await experimentResetAssignment({ path: { id: target.id }, headers: { 'Idempotency-Key': idempotencyKey() }, body: { confirm: true } })
    if (disposed.value) return
    if (result.error) throw result.error
    operation.value = result.data
    await refreshList()
  } catch (error) {
    if (disposed.value) return
    const reason = diagnosticFromError(error, 'EXPERIMENT_RESET_FAILED', '无法确认工作区重建结果。请刷新作业核对状态，勿重复提交。', false)
    diagnostic.value = reason
    if (reason.status === 409 || reason.status === 422) {
      reason.nextStep = '请核对最新状态、有效提交时段和进行中的操作，再决定是否需要重建。'
      await refreshList()
    }
  } finally {
    resetting.value = false
  }
}
function onVisible() {
  if (document.visibilityState === 'visible' && !polling.value && !open.value && !diagnostic.value) void refresh()
}
onMounted(() => {
  void load()
  document.addEventListener('visibilitychange', onVisible)
})
onScopeDispose(() => document.removeEventListener('visibilitychange', onVisible))
</script>
<style scoped>
h2, h3 { margin-inline-end: auto; }
.student-grade { display: grid; gap: var(--space-3); border-block-start: 1px solid var(--md-sys-color-outline-variant); padding-block-start: var(--space-3); }
.work-row { border-block-start: 1px solid var(--md-sys-color-outline-variant); padding-block: var(--space-3); }
.work-row a { margin-inline-start: auto; }
</style>
