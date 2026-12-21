<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <div class="lw-actions">
        <RouterLink :to="`/experiments/experiments/${experimentId}`">← 返回实验</RouterLink>
        <RouterLink v-if="release" :to="{ path: `/experiments/experiments/${experimentId}`, query: { tab: 'gradebook' } }">查看我的成绩</RouterLink>
        <RouterLink v-if="release" :to="{ path: `/experiments/experiments/${experimentId}`, query: { tab: 'submissions' } }">查看提交与评测</RouterLink>
      </div>
      <h1>作业工作区</h1>
      <p v-if="release">v{{ release.version }} · {{ release.snapshot.title }} · 截止 {{ formatTimestamp(release.snapshot.dueAt) }}</p>
    </header>
    <div :class="['workbench', { 'workbench--split': release && workspace && ready.length > 0 }]">
      <section v-if="release" class="md-card lw-card instructions-pane" aria-labelledby="assignment-instructions-title">
        <div class="lw-actions pane-header">
          <h2 id="assignment-instructions-title">实验指导书</h2>
          <button type="button" class="text-button small" data-testid="toggle-instructions" @click="instructionsOpen = !instructionsOpen">{{ instructionsOpen ? '收起' : '展开' }}</button>
        </div>
        <div v-show="instructionsOpen" class="instructions-body">
          <p class="lw-pre">{{ release.snapshot.instructions }}</p>
          <p v-if="release.snapshot.grader?.inputPaths?.length" class="lw-hint">
            需提交文件：<code>{{ release.snapshot.grader.inputPaths.join('、') }}</code> · {{ release.snapshot.evalLimit ? `最多评测 ${release.snapshot.evalLimit} 次` : '评测次数不限' }}
          </p>
        </div>
      </section>
      <div class="work-pane">
        <DiagnosticBanner v-if="diagnostic" :diagnostic="diagnostic" @retry="load" />
        <section v-else-if="!workspace" class="md-card lw-card">
          <h2>工作区进度</h2>
          <p role="status" data-testid="assignment-workspace-state">{{ progress }}</p>
          <p v-if="hint" class="lw-hint">{{ hint }}</p>
          <progress v-if="waiting" aria-label="等待工作区" />
          <div class="lw-actions">
            <RouterLink v-if="stopped && assignment?.workspaceId" class="outlined-button" :to="{ path: `/workspaces/${assignment.workspaceId}`, query: { projectId: assignment.projectId } }" data-testid="assignment-stopped">查看工作区详情</RouterLink>
            <button type="button" class="text-button" :disabled="loading" @click="load">刷新状态</button>
          </div>
          <p v-if="history && release" class="lw-hint">返回实验，在「提交与评测」查看历史记录。如需继续操作，请在「我的作业」核对 v{{ release.version }} 的最新状态。</p>
        </section>
        <section v-else-if="assignment && release" class="md-card lw-card">
          <div class="lw-actions pane-header">
            <h2>{{ workspace.name }}</h2>
            <div class="lw-actions">
              <button
                v-if="ready.length"
                type="button"
                class="tonal-button small"
                data-testid="assignment-terminal-toggle"
                @click="terminalOpen = !terminalOpen"
              >
                {{ terminalOpen ? '收起终端' : '打开终端' }}
              </button>
              <RouterLink class="text-button small" :to="workspaceDetailLink(workspace.id, assignment.projectId)">工作区详情</RouterLink>
            </div>
          </div>
          <p v-if="!ready.length" role="status">{{ progress }}</p>
          <ul v-if="unavailable.length" class="failures">
            <li v-for="message in unavailable" :key="message">{{ message }}</li>
          </ul>
          <div v-if="!ready.length" class="lw-actions">
            <button type="button" class="text-button" :disabled="loading" @click="load">刷新资源</button>
          </div>
          <AssignmentEditor
            v-else
            :key="workspace.id"
            :resources="ready"
            :assignment="assignment"
            :release="release"
            @resource-change="activeResourceId = $event"
          />
          <section v-if="terminalOpen && activeTerminalId" class="embedded-terminal" aria-label="作业终端" data-testid="assignment-embedded-terminal">
            <div class="lw-actions pane-header">
              <h3>终端 · <code>{{ activeTerminalLabel }}</code></h3>
              <button type="button" class="text-button small" @click="terminalOpen = false">隐藏终端</button>
            </div>
            <WorkspaceTerminal :key="activeTerminalId" :resource-id="activeTerminalId" />
          </section>
        </section>
      </div>
    </div>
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
import { resourceStateLabel } from '@/utils/workspace'
import { ASSIGNMENT_STATUS_LABEL, assignmentProgress, assignmentWaiting, assignmentWorkspaceHint, canRestoreAssignment } from './labels'
import { useCourseRole } from './useCourseRole'
import AssignmentEditor from './components/AssignmentEditor.vue'
import WorkspaceTerminal from '@/views/workspace/WorkspaceTerminal.vue'

const route = useRoute()
const experimentId = computed(() => String(route.params.experimentId))
const assignmentId = computed(() => String(route.params.assignmentId))
const assignment = shallowRef<Assignment>()
const release = shallowRef<Release>()
const workspace = shallowRef<Workspace>()
const ready = shallowRef<ResourceBinding[]>([])
const unavailable = shallowRef<string[]>([])
const instructionsOpen = ref(true)
const terminalOpen = ref(false)
const activeResourceId = ref('')
const activeTerminalId = computed(() => {
  if (activeResourceId.value && ready.value.some(r => r.resourceId === activeResourceId.value)) return activeResourceId.value
  return ready.value[0]?.resourceId ?? ''
})
const activeTerminalLabel = computed(() => ready.value.find(r => r.resourceId === activeTerminalId.value)?.logicalName ?? '')
function workspaceDetailLink(workspaceId: string, projectId: string) {
  return {
    path: `/workspaces/${workspaceId}`,
    query: { projectId, fromExperiment: experimentId.value, fromAssignment: assignmentId.value },
  }
}
const courseId = ref<string | null>(null)
const { role, roleState, load: loadRole, onScopeChanged, reset: resetRole } = useCourseRole(() => courseId.value)
const diagnostic = ref<DiagnosticViewModel | null>(null)
const progress = ref('')
const hint = ref('')
const stopped = ref(false)
const history = ref(false)
const loading = ref(false)
const waiting = ref(false)
let generation = 0
onScopeDispose(() => { generation++; waiting.value = false })
useVisiblePolling(load, waiting, 2000, 8000)

function showProgress(item: Assignment, status: string) {
  workspace.value = undefined
  ready.value = []
  unavailable.value = []
  waiting.value = assignmentWaiting(status)
  stopped.value = status === 'workspace_stopped'
  history.value = ['workspace_deleted', 'workspace_deleting', 'deleted', 'expired', 'failed', 'workspace_failed'].includes(status)
  progress.value = status === item.status ? assignmentProgress(item) : ASSIGNMENT_STATUS_LABEL[status]
  const mode = release.value?.snapshot.assignmentMode
  const selfRestore = !!courseId.value && canRestoreAssignment(item, false, mode === 'individual')
  hint.value = assignmentWorkspaceHint(status, mode === 'group', selfRestore)
  if (status === 'workspace_stopped' && !item.workspaceId) hint.value = '未获得原工作区信息，请刷新作业或联系教师。'
  if (status === 'workspace_deleted' && item.status === 'ready') hint.value = '原工作区已删除，不能再启动。历史提交和已发布的成绩仍保留。请返回原实验并刷新作业。'
}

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
    if (item.id !== assignmentId.value) {
      diagnostic.value = makeDiagnostic('ASSIGNMENT_MISMATCH', '作业信息不匹配。请从原实验重新打开。')
      return
    }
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
    if (item.status !== 'ready' || !item.workspaceId) {
      showProgress(item, item.status)
      return
    }
    const ws = await getWorkspace({ path: { id: item.workspaceId } })
    if (current !== generation) return
    if (ws.error) throw ws.error
    if (ws.data.id !== item.workspaceId || ws.data.projectId !== item.projectId) {
      diagnostic.value = makeDiagnostic('WORKSPACE_MISMATCH', '工作区与作业不匹配，请返回实验并刷新作业。')
      return
    }
    // The workspace can change between the two authorized reads. Never treat old
    // member bindings as usable once the workspace has stopped or been deleted.
    if (ws.data.status !== 'ready') {
      const status = ws.data.status
      if (status === 'deleted' || status === 'deleting' || status === 'stopped') showProgress(item, `workspace_${status}`)
      else if (['creating', 'updating', 'upgrading', 'starting', 'stopping'].includes(status)) showProgress(item, 'workspace_updating')
      else if (['failed', 'upgrade_failed'].includes(status)) showProgress(item, 'workspace_failed')
      else showProgress(item, 'workspace_unavailable')
      return
    }
    const rows = await Promise.all(ws.data.resources.filter(binding => !binding.shared).map(async binding => ({ binding, result: await getResource({ path: { id: binding.resourceId } }) })))
    if (current !== generation) return
    const available: ResourceBinding[] = []
    const messages: string[] = []
    let starting = false
    let stoppedContainer = false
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
        stoppedContainer ||= resource.status === 'stopped'
        messages.push(`${binding.logicalName}：${resourceStateLabel(resource)} ${resource.diagnosticCode ?? ''}`)
      }
    }
    workspace.value = ws.data
    ready.value = available
    unavailable.value = messages
    waiting.value = starting && !available.length
    progress.value = waiting.value ? '正在准备容器，页面会自动更新。'
      : stoppedContainer ? '作业容器已停止。请在工作区详情启动对应容器，就绪后返回并刷新资源。'
        : '没有可用于提交的运行中容器。请刷新资源；若仍不可用，请联系教师核对模板和资源状态。'
  } catch (error) {
    if (current !== generation) return
    diagnostic.value = diagnosticFromError(error, 'ASSIGNMENT_LOAD_FAILED', '读取作业工作区失败，请从原实验重新打开。')
    if (diagnostic.value.status === 403 || diagnostic.value.status === 404) {
      clearWorkspace()
      diagnostic.value.nextStep = '无法确认作业或工作区访问权限。请从原实验刷新作业，或联系教师核对课程及小组成员身份。'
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
  stopped.value = history.value = false
  hint.value = ''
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
.workbench { display: grid; gap: var(--space-4); grid-template-columns: minmax(0, 1fr); }
@media (min-width: 1120px) {
  .workbench--split {
    grid-template-columns: minmax(280px, 34%) minmax(0, 1fr);
    align-items: start;
  }
  .workbench--split .instructions-pane {
    position: sticky;
    top: calc(var(--app-top-bar-height) + var(--space-4));
    max-height: calc(100vh - var(--app-top-bar-height) - var(--space-8));
    overflow-y: auto;
  }
}
.work-pane { display: grid; gap: var(--space-4); min-width: 0; }
.instructions-pane, .instructions-body { display: grid; gap: var(--space-2); min-width: 0; }
.pane-header { align-items: center; justify-content: space-between; }
h2 { overflow-wrap: anywhere; margin-inline-end: auto; }
.embedded-terminal {
  display: grid;
  gap: var(--space-2);
  padding-top: var(--space-3);
  border-top: 1px solid var(--md-sys-color-outline-variant);
}
.embedded-terminal h3 { font: var(--md-sys-title-small); }
.failures { padding-inline-start: 1em; }
</style>
