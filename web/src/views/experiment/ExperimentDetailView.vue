<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <RouterLink v-if="experiment?.courseId" :to="`/experiments/experiments?courseId=${experiment.courseId}`">返回{{ course?.name ?? '课程' }}的实验</RouterLink>
      <div class="lw-actions">
        <h1 data-testid="experiment-title">{{ experiment?.title ?? '实验' }}</h1>
        <button type="button" class="text-button small" aria-label="刷新实验和权限" :disabled="context.kind === 'loading'" data-testid="experiment-refresh" @click="load()">刷新</button>
      </div>
      <p v-if="course?.archivedAt">本课程已归档，仅可查看历史记录。</p>
      <p v-else-if="isAssistant" data-testid="assistant-scope">{{ canReview ? '助教视图：仅显示所负责班级的学生和组员全部在这些班级内的小组。导出的成绩也只包含负责范围。' : '你尚未分配班级。教师分班后，请刷新实验和权限。' }}</p>
      <p v-else-if="context.kind === 'success'">{{ staff ? '管理实验版本与学生作业，在提交记录中查看评测和申诉。' : '在「我的作业」查看本版本状态，并直达「我的成绩」和「提交与评测」。' }}</p>
    </header>
    <AsyncStateView :state="context" @retry="load">
      <template #success>
        <div v-if="experiment" class="experiment-detail">
          <div v-if="tabs.length > 1" class="lw-tabs" role="group" aria-label="实验内容">
            <button v-for="t in tabs" :key="t.id" type="button" class="lw-tab" :class="{ active: tab === t.id }" :aria-pressed="tab === t.id" :data-testid="`experiment-tab-${t.id}`" @click="tab = t.id">{{ t.label }}</button>
          </div>
          <p v-if="notice" role="status">{{ notice }}</p>
          <DiagnosticBanner v-if="versions.kind === 'error'" :diagnostic="versions.diagnostic" @retry="loadReleases" />
          <section v-if="tab === 'releases' && staff" class="md-card lw-card" aria-labelledby="experiment-releases-title">
            <div class="lw-actions">
              <h2 id="experiment-releases-title">实验版本</h2>
              <button v-if="teacher && !archived" type="button" class="filled-button" data-testid="release-publish-open" @click="openPublish">发布实验版本</button>
            </div>
            <p v-if="versions.kind === 'empty'" class="lw-hint">尚未发布。发布后，学生才能开始作业。</p>
            <DataTable v-if="releases.length" :columns="releaseColumns" :rows="releases" aria-label="已发布的实验版本">
              <template #version="{ row }">v{{ row.version }}</template>
              <template #title="{ row }">{{ row.snapshot.title }}</template>
              <template #gradeVisibility="{ row }">{{ GRADE_VISIBILITY_LABEL[row.snapshot.gradeVisibility ?? 'after_release'] }}</template>
              <template #evalLimit="{ row }">{{ row.snapshot.evalLimit ? `${row.snapshot.evalLimit} 次` : '不限' }}</template>
              <template #graderTemplate="{ row }">{{ GRADER_TEMPLATE_LABEL[row.snapshot.graderTemplate ?? 'custom'] }}</template>
              <template #rubric="{ row }">{{ row.snapshot.rubric?.length ?? 0 }} 项</template>
              <template #dueAt="{ row }">{{ formatTimestamp(row.snapshot.dueAt) }}</template>
            </DataTable>
          </section>
          <template v-else-if="tab === 'assignments' && !restricted">
            <p v-if="versions.kind === 'empty'" role="status">还没有发布的实验版本，请等待教师发布。</p>
            <AssignmentsPanel v-else-if="releases.length" :key="experiment.id" :experiment="experiment" :releases="releases" :staff="staff" :assistant="isAssistant" :archived="archived" :students="students" :grades="grades" @grades="loadGrades" @open-gradebook="tab = 'gradebook'" @open-submissions="tab = 'submissions'" />
          </template>
          <ExtensionsPanel v-else-if="tab === 'extensions' && teacher && course" :experiment-id="experiment.id" :course-id="course.id" :releases="releases" :students="students" :archived="archived" />
          <SubmissionsPanel v-else-if="tab === 'submissions' && !restricted" :experiment-id="experiment.id" :staff="staff" :archived="archived" :releases="releases" :grades="grades" @grades="loadGrades" @work="tab = 'assignments'" />
          <GradebookPanel v-else-if="tab === 'gradebook' && !restricted" :experiment-id="experiment.id" :staff="staff" :teacher="teacher" :archived="archived" :course="!!course" :releases="releases" :state="grades" @reload="loadGrades" />
        </div>
      </template>
    </AsyncStateView>
    <PublishReleaseDialog v-if="publishing && experiment && teacher && !archived" open :title="experiment.title" :project-id="experiment.projectId" :course-id="experiment.courseId" :busy="publishBusy" :diagnostic="publishDiagnostic" @close="publishing = false" @publish="publish" />
  </div>
</template>
<script setup lang="ts">
import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { RouterLink, useRoute } from 'vue-router'
import { experimentGet, experimentGetCourse, experimentGradebook, experimentListReleases, experimentPublishRelease, getPlatformProject, type Course, type Experiment, type ExperimentPublishRelease, type PlatformProject } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { formatTimestamp, idempotencyKey } from '@/utils/format'
import { canMutate } from '@/utils/projectAccess'
import { GRADER_TEMPLATE_LABEL, GRADE_VISIBILITY_LABEL } from './labels'
import { useCourseRole } from './useCourseRole'
import { provideCourseRecovery, useCollection } from './teaching'
import PublishReleaseDialog from './components/PublishReleaseDialog.vue'
import AssignmentsPanel from './components/AssignmentsPanel.vue'
import ExtensionsPanel from './components/ExtensionsPanel.vue'
import SubmissionsPanel from './components/SubmissionsPanel.vue'
import GradebookPanel from './components/GradebookPanel.vue'

const route = useRoute()
const experimentId = computed(() => String(route.params.experimentId))
const experiment = shallowRef<Experiment>()
const context = shallowRef<AsyncState<Experiment>>({ kind: 'idle' })
const course = shallowRef<Course>()
const project = shallowRef<PlatformProject>()
const { isStaff, isTeacher, isAssistant, canReview, students, roleState, load: loadRole, reset: resetRole, onScopeChanged } = useCourseRole(() => experiment.value?.courseId ?? null)
const restricted = computed(() => isAssistant.value && !canReview.value)
const archived = computed(() => !!course.value?.archivedAt)
const staff = computed(() => course.value ? isStaff.value : canMutate(project.value?.effectiveRole))
const teacher = computed(() => course.value ? isTeacher.value : staff.value && project.value?.effectiveRole !== 'editor')
const { state: versions, items: releases, load: loadReleases, reset: resetReleases } = useCollection(cursor => experimentListReleases({ path: { id: experimentId.value }, query: { limit: 100, cursor } }), 'EXPERIMENT_RELEASES_FAILED', '实验版本')
const { state: grades, load: loadGrades, reset: resetGrades } = useCollection(cursor => experimentGradebook({ path: { id: experimentId.value }, query: { limit: 100, cursor } }), 'EXPERIMENT_GRADEBOOK_FAILED', '成绩册')
const tab = ref('')
const notice = ref('')
const publishing = ref(false)
const publishBusy = ref(false)
const publishDiagnostic = ref<DiagnosticViewModel | null>(null)
const tabs = computed(() => {
  const options = []
  if (staff.value) options.push({ id: 'releases', label: teacher.value ? '发布' : '实验版本' })
  if (restricted.value) return options
  options.push({ id: 'assignments', label: staff.value ? '作业' : '我的作业' }, { id: 'submissions', label: '提交与评测' })
  if (teacher.value && course.value) options.push({ id: 'extensions', label: '延期' })
  options.push({ id: 'gradebook', label: staff.value ? '成绩册' : '我的成绩' })
  return options
})
const releaseColumns = [
  { key: 'version', title: '版本' }, { key: 'title', title: '标题' }, { key: 'gradeVisibility', title: '成绩可见性' },
  { key: 'evalLimit', title: '评测次数' }, { key: 'graderTemplate', title: '评分模板' }, { key: 'rubric', title: '评分项' }, { key: 'dueAt', title: '截止时间' },
]
let generation = 0
onScopeDispose(() => { generation++ })
async function load(recovering = false) {
  const id = experimentId.value
  const current = ++generation
  context.value = { kind: 'loading', message: '加载实验…' }
  resetGrades()
  resetReleases()
  resetRole()
  tab.value = ''
  publishing.value = publishBusy.value = false
  publishDiagnostic.value = null
  experiment.value = course.value = project.value = undefined
  notice.value = ''
  try {
    const result = await experimentGet({ path: { id } })
    if (current !== generation) return
    if (result.error) throw result.error
    experiment.value = result.data
    if (result.data.courseId) {
      const [info] = await Promise.all([experimentGetCourse({ path: { id: result.data.courseId } }), loadRole()])
      if (current !== generation) return
      if (info.error) throw info.error
      if (roleState.value.kind === 'error') {
        experiment.value = undefined
        context.value = roleState.value
        return
      }
      course.value = info.data
    } else {
      const info = await getPlatformProject({ path: { id: result.data.projectId } })
      if (current !== generation) return
      if (info.error) throw info.error
      project.value = info.data
    }
    await loadReleases()
    if (current !== generation) return
    if (restricted.value) tab.value = 'releases'
    else if (recovering) tab.value = ''
    else if (route.query.tab === 'gradebook') tab.value = 'gradebook'
    else if (route.query.tab === 'submissions' || route.query.submission) tab.value = 'submissions'
    else tab.value = staff.value ? 'releases' : 'assignments'
    context.value = { kind: 'success', data: result.data }
  } catch (error) {
    if (current !== generation) return
    experiment.value = undefined
    resetRole()
    context.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'EXPERIMENT_LOAD_FAILED', '加载实验失败。') }
  }
}
function openPublish() {
  publishDiagnostic.value = null
  publishing.value = true
}
async function publish(body: ExperimentPublishRelease) {
  const id = experimentId.value
  const current = generation
  publishBusy.value = true
  publishDiagnostic.value = null
  try {
    const result = await experimentPublishRelease({ path: { id }, headers: { 'Idempotency-Key': idempotencyKey() }, body })
    if (current !== generation) return
    if (result.error) {
      const diagnostic = diagnosticFromError(result.error, 'EXPERIMENT_PUBLISH_FAILED', '发布失败，请检查评分器与模板设置。')
      if (diagnostic.status === 403 || diagnostic.status === 404) void recover(diagnostic)
      else publishDiagnostic.value = diagnostic
      return
    }
    publishing.value = false
    notice.value = `已发布 v${result.data.version}。`
    await loadReleases()
  } finally {
    if (current === generation) publishBusy.value = false
  }
}
async function recover(diagnostic: DiagnosticViewModel) {
  if (context.value.kind !== 'success') return
  const id = experimentId.value
  await load(true)
  if (experimentId.value === id && context.value.kind === 'success') notice.value = `已清除原有数据并重新读取权限。请核对负责班级，重新选择页签。（${diagnostic.code}）`
}
provideCourseRecovery(recover)
onScopeChanged(load)
watch(experimentId, () => load(), { immediate: true })
watch(tab, value => {
  notice.value = ''
  if (restricted.value) return
  // Students land on "我的作业": load their own grades there so the status
  // summary is accurate without an extra hop. Landing directly on a specific
  // submission keeps the existing submissions-driven refresh instead.
  if (value === 'gradebook' || (value === 'assignments' && !staff.value)) void loadGrades()
})
</script>
<style scoped>
.lw-page, .experiment-detail { display: grid; min-inline-size: 0; grid-template-columns: minmax(0, 1fr); gap: var(--space-4); }
.lw-page-header { overflow-wrap: anywhere; }
.lw-actions h2 { margin-inline-end: auto; }
</style>
