<template>
  <section class="md-card lw-card" aria-labelledby="assignments-title">
    <div class="lw-actions">
      <h2 id="assignments-title">{{ staff ? '作业管理' : '我的作业' }}</h2>
      <button type="button" class="text-button small" :disabled="state.kind === 'loading'" @click="diagnostic = null; load()">刷新作业</button>
    </div>
    <DiagnosticBanner v-if="diagnostic" :diagnostic="diagnostic" :retryable="false" />
    <template v-if="!staff && current">
      <label v-if="releases.length > 1" class="lw-field">
        <span class="lw-field-label">选择实验版本</span>
        <select v-model="versionId" class="text-input" data-testid="assignment-version">
          <option v-for="release in releases" :key="release.id" :value="release.id">v{{ release.version }} · {{ release.snapshot.title }}</option>
        </select>
      </label>
      <h3>v{{ current.version }} · {{ current.snapshot.title }}</h3>
      <p class="lw-pre">{{ current.snapshot.instructions }}</p>
      <p class="lw-hint">{{ ASSIGNMENT_MODE_LABEL[current.snapshot.assignmentMode] }}作业 · {{ formatTimestamp(current.snapshot.opensAt) }} 开放 · {{ formatTimestamp(current.snapshot.dueAt) }} 截止<span v-if="current.snapshot.lateUntil"> · 可迟交至 {{ formatTimestamp(current.snapshot.lateUntil) }}</span></p>
      <p class="lw-hint">提交 {{ current.snapshot.grader.inputPaths.join('、') }} · {{ current.snapshot.evalLimit ? `最多评测 ${current.snapshot.evalLimit} 次` : '评测次数不限' }} · {{ GRADE_VISIBILITY_LABEL[current.snapshot.gradeVisibility ?? 'after_release'] }}</p>
    </template>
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
            <RouterLink v-if="!experiment.courseId && !row.preview && row.workspaceId && row.status === 'ready'" :to="workspaceLink(row.id)">进入工作区编辑与提交</RouterLink>
            <button v-if="!archived && !row.preview && ['ready', 'failed'].includes(row.status)" type="button" class="danger-button small" :disabled="!!operation || resetting" :data-testid="`assignment-reset-${row.id}`" @click="resetTarget = row">重置</button>
          </template>
        </DataTable>
        <template v-else>
          <div v-for="assignment in mine" :key="assignment.id" class="lw-actions work-row">
            <span>{{ formatTimestamp(assignment.createdAt) }}</span>
            <span role="status">{{ assignmentProgress(assignment) }}</span>
            <RouterLink v-if="!archived && assignment.workspaceId && assignment.status === 'ready'" class="filled-button" :to="workspaceLink(assignment.id)" data-testid="assignment-workspace">进入工作区编辑与提交</RouterLink>
            <span v-else-if="assignment.status === 'failed'" class="lw-hint">请联系教师检查模板、资源额度和集群后重置作业。</span>
            <span v-else-if="assignment.status === 'ready' && !assignment.workspaceId" class="lw-hint">尚未获得工作区信息，请刷新或联系教师。</span>
          </div>
        </template>
      </template>
    </AsyncStateView>
    <CreateAssignmentDialog v-if="open && current" :experiment="experiment" :releases="releases" :initial="current" :staff="staff" :assistant="assistant" :students="students" @close="open = false" @created="created" />
    <ConfirmDialog :open="!!resetTarget" title="重置作业" description="重置会重建学生环境。请先导出需要保留的文件。" confirm-text="重置" severity="error" @confirm="runReset" @cancel="resetTarget = null" />
  </section>
</template>
<script setup lang="ts">
import { computed, onMounted, onScopeDispose, ref } from 'vue'
import { RouterLink, useRouter } from 'vue-router'
import { experimentGetOperation, experimentListAssignments, experimentResetAssignment, type Assignment, type CourseMember, type Experiment, type ExperimentAccepted, type Release } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, type DiagnosticViewModel } from '@/types/async'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { ASSIGNMENT_MODE_LABEL, assignmentProgress, GRADE_VISIBILITY_LABEL } from '../labels'
import { useCollection, watchCourseDenial } from '../teaching'
import CreateAssignmentDialog from './CreateAssignmentDialog.vue'

const props = defineProps<{ experiment: Experiment; releases: Release[]; staff: boolean; assistant: boolean; archived: boolean; students: CourseMember[] }>()
const router = useRouter()
const { state, items, load, refresh: refreshList } = useCollection(cursor => experimentListAssignments({ path: { id: props.experiment.id }, query: { limit: 100, cursor } }), 'EXPERIMENT_ASSIGNMENTS_FAILED', '作业')
const columns = [{ key: 'id', title: '作业编号' }, { key: 'releaseId', title: '版本' }, { key: 'status', title: '状态' }, { key: 'actions', title: '操作' }]
const versionId = ref(props.releases[0]?.id)
const current = computed(() => props.releases.find(r => r.id === versionId.value))
const mine = computed(() => items.value.filter(a => a.releaseId === versionId.value && !a.preview))
const existing = computed(() => mine.value.some(a => !['deleted', 'expired'].includes(a.status)))
const open = ref(false)
const resetTarget = ref<Assignment | null>(null)
const resetting = ref(false)
const operation = ref<ExperimentAccepted | null>(null)
const diagnostic = ref<DiagnosticViewModel | null>(null)
watchCourseDenial(() => diagnostic.value, () => state.value.kind === 'error' ? state.value.diagnostic : null)
const disposed = ref(false)
onScopeDispose(() => { disposed.value = true })
const polling = computed(() => !disposed.value && !diagnostic.value && (!!operation.value || items.value.some(a => ['creating', 'resetting', 'deleting'].includes(a.status))))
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
  if (operation.value) {
    const result = await experimentGetOperation({ path: { id: operation.value.operationId } })
    if (result.error) {
      diagnostic.value = diagnosticFromError(result.error, 'ASSIGNMENT_STATUS_FAILED', '读取作业进度失败，请刷新作业。')
      operation.value = null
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
  if (!target) return
  resetTarget.value = null
  resetting.value = true
  diagnostic.value = null
  try {
    const result = await experimentResetAssignment({ path: { id: target.id }, headers: { 'Idempotency-Key': idempotencyKey() }, body: { confirm: true } })
    if (result.error) diagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_RESET_FAILED', '重置作业失败。')
    else created(result.data)
  } finally {
    resetting.value = false
  }
}
onMounted(load)
</script>
<style scoped>
h2 { margin-inline-end: auto; }
.work-row { border-block-start: 1px solid var(--md-sys-color-outline-variant); padding-block: var(--space-3); }
.work-row a { margin-inline-start: auto; }
</style>
