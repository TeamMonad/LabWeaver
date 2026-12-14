<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <RouterLink :to="`/experiments/experiments/${experimentId}`">返回实验</RouterLink>
      <h1>作业工作区</h1>
      <p v-if="release">v{{ release.version }} · {{ release.snapshot.title }} · 截止 {{ formatTimestamp(release.snapshot.dueAt) }}</p>
    </header>
    <p v-if="release" class="lw-pre">{{ release.snapshot.instructions }}</p>
    <DiagnosticBanner v-if="diagnostic" :diagnostic="diagnostic" @retry="load" />
    <section v-else-if="!workspace" class="md-card lw-card">
      <h2>工作区进度</h2>
      <p role="status">{{ progress }}</p>
      <progress v-if="waiting" aria-label="等待工作区" />
      <div class="lw-actions"><button type="button" class="text-button" :disabled="loading" @click="load">刷新状态</button></div>
    </section>
    <section v-else-if="assignment && release" class="md-card lw-card">
      <div class="lw-actions">
        <h2>{{ workspace.name }}</h2>
        <RouterLink :to="{ path: `/workspaces/${workspace.id}`, query: { projectId: assignment.projectId } }">查看工作区详情</RouterLink>
      </div>
      <p v-if="!ready.length" role="status">{{ progress }}</p>
      <ul v-if="unavailable.length" class="failures">
        <li v-for="message in unavailable" :key="message">{{ message }}</li>
      </ul>
      <div v-if="!ready.length" class="lw-actions">
        <button type="button" class="text-button" :disabled="loading" @click="load">刷新资源</button>
      </div>
      <AssignmentEditor v-else :key="workspace.id" :resources="ready" :assignment="assignment" :release="release" />
    </section>
  </div>
</template>
<script setup lang="ts">
import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { RouterLink, useRoute } from 'vue-router'
import { experimentGet, experimentGetAssignment, experimentGetCourse, experimentListReleases, getWorkspace, getResource, type Assignment, type Workspace, type Release, type ResourceBinding } from '@labweaver/client-sdk'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { collectCursorPages } from '@/utils/cursorPagination'
import { formatTimestamp } from '@/utils/format'
import { resourceStateLabel, workspaceStateLabel } from '@/utils/workspace'
import { assignmentProgress } from './labels'
import { useCourseRole } from './useCourseRole'
import AssignmentEditor from './components/AssignmentEditor.vue'

const route = useRoute()
const experimentId = computed(() => String(route.params.experimentId))
const assignmentId = computed(() => String(route.params.assignmentId))
const assignment = shallowRef<Assignment>()
const release = shallowRef<Release>()
const workspace = shallowRef<Workspace>()
const ready = shallowRef<ResourceBinding[]>([])
const unavailable = shallowRef<string[]>([])
const courseId = ref<string | null>(null)
const { role, roleState, load: loadRole, onScopeChanged, reset: resetRole } = useCourseRole(() => courseId.value)
const diagnostic = ref<DiagnosticViewModel | null>(null)
const progress = ref('')
const loading = ref(false)
const waiting = ref(false)
let generation = 0
onScopeDispose(() => { generation++; waiting.value = false })
useVisiblePolling(load, waiting, 2000, 8000)

// No project, workspace or resource ID is taken from the URL. Only follow an
// authorized assignment and a release in the requested experiment.
async function load() {
  if (loading.value) return
  const current = generation
  loading.value = true
  diagnostic.value = null
  try {
    const result = await experimentGetAssignment({ path: { id: assignmentId.value } })
    if (current !== generation) return
    if (result.error) throw result.error
    const item = result.data
    assignment.value = item
    if (item.preview) {
      diagnostic.value = makeDiagnostic('ASSIGNMENT_PREVIEW', '预览环境不能提交作业，请从实验进入正式作业。')
      return
    }
    if (!release.value || release.value.id !== item.releaseId) {
      const id = experimentId.value
      const [experiment, versions] = await Promise.all([
        experimentGet({ path: { id } }),
        collectCursorPages(cursor => experimentListReleases({ path: { id }, query: { limit: 100, cursor } })),
      ])
      if (current !== generation) return
      if (experiment.error) throw experiment.error
      const version = versions.items.find(v => v.id === item.releaseId && v.experimentId === id)
      if (!version) {
        diagnostic.value = makeDiagnostic('ASSIGNMENT_WRONG_EXPERIMENT', '作业不属于此实验。请从「我的作业」重新打开。')
        return
      }
      courseId.value = experiment.data.courseId ?? null
      if (courseId.value) {
        const [course] = await Promise.all([experimentGetCourse({ path: { id: courseId.value } }), loadRole()])
        if (current !== generation) return
        if (course.error) throw course.error
        if (roleState.value.kind === 'error') {
          diagnostic.value = roleState.value.diagnostic
          return
        }
        if (role.value !== 'student' || course.data.archivedAt) {
          diagnostic.value = makeDiagnostic('ASSIGNMENT_READ_ONLY', '只有未归档课程的学生能在此编辑和提交作业。')
          return
        }
      }
      release.value = version
    }
    waiting.value = ['creating', 'resetting'].includes(item.status)
    if (item.status !== 'ready' || !item.workspaceId) {
      workspace.value = undefined
      progress.value = waiting.value ? assignmentProgress(item) : `${assignmentProgress(item)}，无法打开工作区。请联系教师核对模板和资源配额，必要时重置作业。`
      return
    }
    const ws = await getWorkspace({ path: { id: item.workspaceId } })
    if (current !== generation) return
    if (ws.error) throw ws.error
    if (ws.data.id !== item.workspaceId || ws.data.projectId !== item.projectId) {
      diagnostic.value = makeDiagnostic('WORKSPACE_MISMATCH', '工作区与作业不匹配，请返回实验并刷新作业。')
      return
    }
    const rows = await Promise.all(ws.data.resources.map(async binding => ({ binding, result: await getResource({ path: { id: binding.resourceId } }) })))
    if (current !== generation) return
    const available: ResourceBinding[] = []
    const messages: string[] = []
    let starting = ws.data.status === 'creating'
    for (const { binding, result } of rows) {
      if (result.error) {
        messages.push(`${binding.logicalName}：${diagnosticFromError(result.error, 'RESOURCE_READ_FAILED', '无法读取，请刷新资源。').message}`)
        continue
      }
      const resource = result.data
      if (resource.kind !== 'container') continue
      if (resource.owner.ownerService !== 'workspace' || resource.owner.ownerId !== item.workspaceId || resource.projectId !== item.projectId || resource.resourceId !== binding.resourceId) {
        messages.push(`${binding.logicalName}：资源归属与作业不符，请联系教师。`)
      } else if (resource.status === 'ready') available.push(binding)
      else {
        starting ||= resource.status === 'creating'
        messages.push(`${binding.logicalName}：${resourceStateLabel(resource)} ${resource.diagnosticCode ?? ''}`)
      }
    }
    workspace.value = ws.data
    ready.value = available
    unavailable.value = messages
    waiting.value = starting && !available.length
    progress.value = waiting.value ? '正在准备容器，页面会自动更新。' : `工作区${workspaceStateLabel(ws.data.status)}，没有可用的运行中容器。请在工作区详情启动容器后刷新；如模板没有容器，请联系教师。`
  } catch (error) {
    if (current !== generation) return
    diagnostic.value = diagnosticFromError(error, 'ASSIGNMENT_LOAD_FAILED', '读取作业工作区失败，请从原实验重新打开。')
    if (diagnostic.value.status === 403 || diagnostic.value.status === 404) {
      clearWorkspace()
      diagnostic.value.nextStep = '作业可能已被重置，或你的课程权限已变化。请从「我的作业」重新进入或联系教师。'
    }
  } finally {
    if (current === generation) {
      loading.value = false
      if (diagnostic.value) waiting.value = false
    }
  }
}
function clearWorkspace() {
  generation++
  loading.value = waiting.value = false
  release.value = workspace.value = assignment.value = undefined
  courseId.value = null
  resetRole()
  ready.value = []
  unavailable.value = []
}
function reload() {
  clearWorkspace()
  progress.value = '正在读取作业…'
  void load()
}
onScopeChanged(reload)
watch([experimentId, assignmentId], reload, { immediate: true })
</script>
<style scoped>
.lw-page { grid-template-columns: minmax(0, 1fr); }
h2 { overflow-wrap: anywhere; margin-inline-end: auto; }
.failures { padding-inline-start: 1em; }
</style>
