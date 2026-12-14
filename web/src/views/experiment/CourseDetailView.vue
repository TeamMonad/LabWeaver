<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <div class="lw-actions">
        <h1 data-testid="course-title">{{ course?.name ?? '课程' }}</h1>
        <button class="text-button small" type="button" :disabled="courseState.kind === 'loading' || roleState.kind === 'loading'" data-testid="course-refresh" @click="loadAll()">刷新课程</button>
        <RouterLink to="/experiments/courses">返回课程列表</RouterLink>
      </div>
      <p v-if="course?.archivedAt">课程已归档，只能查看已有记录。</p>
      <p v-else-if="canManage">在「邀请码」邀请学生，或导入名单。打开课程实验后即可新建实验并发布。</p>
      <p v-else-if="isAssistant">{{ canReview ? '助教仅可查看负责班级的学生及其作业；小组须所有成员都在负责的班级内。' : '你是未分班的助教。请联系教师分配班级，之后刷新课程。' }}</p>
      <p v-else-if="course">打开课程实验，查看实验说明、作业与成绩。</p>
    </header>

    <p v-if="notice" role="status">{{ notice }}</p>
    <DiagnosticBanner v-if="roleState.kind === 'error' && courseState.kind !== 'error'" :diagnostic="roleState.diagnostic" @retry="loadAll()" />
    <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" :retryable="false" :severity="actionDiagnostic.code === 'COURSE_FORCE_UPGRADE_OK' ? 'info' : 'error'" />

    <AsyncStateView :state="courseState" empty-text="课程不存在。" @retry="loadAll">
      <template #success="{ data: loaded }">
        <div v-if="course && loaded.id === course.id && roleState.kind === 'success'" class="course-detail">
          <div v-if="visibleTabs.length > 1" class="lw-tabs" role="group" aria-label="课程内容">
            <button
              v-for="t in visibleTabs"
              :key="t.id"
              type="button"
              class="lw-tab"
              :class="{ active: tab === t.id }"
              :aria-pressed="tab === t.id"
              :data-testid="`course-tab-${t.id}`"
              @click="tab = t.id"
            >{{ t.label }}</button>
          </div>

          <section v-if="tab === 'overview'" class="md-card lw-card" aria-labelledby="course-overview-title">
            <h2 id="course-overview-title">概览</h2>
            <dl class="course-overview">
              <div><dt>学期</dt><dd>{{ course.term ?? '—' }}</dd></div>
              <div><dt>状态</dt><dd>{{ course.archivedAt ? `已归档（${formatTimestamp(course.archivedAt)}）` : '进行中' }}</dd></div>
              <div><dt>并发上限</dt><dd>{{ course.concurrencyCap }}</dd></div>
              <div><dt>小组人数</dt><dd>{{ course.groupMin == null && course.groupMax == null ? '不限' : `${course.groupMin ?? '?'} – ${course.groupMax ?? '?'}` }}</dd></div>
              <div v-if="canManage"><dt>邀请码</dt><dd>{{ course.inviteEnabled ? '已开启' : '未开启' }}</dd></div>
              <div v-if="isTeacher"><dt>付款项目</dt><dd><code class="lw-mono">{{ shortId(course.billingProjectId) }}</code></dd></div>
              <div v-if="ownMember"><dt>我的角色</dt><dd>{{ COURSE_ROLE_LABEL[ownMember.role] }}</dd></div>
              <div v-if="isAssistant"><dt>负责班级</dt><dd>{{ assignedClasses }}</dd></div>
            </dl>
            <div class="lw-actions">
              <RouterLink class="filled-button" :to="`/experiments/experiments?courseId=${course.id}`" data-testid="course-experiments-link">查看课程实验</RouterLink>
              <template v-if="canManage">
                <button type="button" class="outlined-button" @click="tab = 'invite'">邀请学生</button>
                <button type="button" class="text-button" data-testid="course-copy" @click="copyOpen = true">复制课程</button>
                <button type="button" class="text-button" data-testid="course-force-upgrade" @click="openForceUpgrade">强制升级</button>
                <button type="button" class="danger-button" data-testid="course-archive" @click="archiveConfirm = true">归档课程</button>
              </template>
            </div>
          </section>

          <CourseMembersPanel v-else-if="tab === 'members' && canReview" :course-id="course.id" :own-id="ownMember?.id" :members="isAssistant ? students : roster" :sections="sections" :manage="canManage" :assistant="isAssistant" @changed="reloadMembers" @denied="recover" @left="leaveCourse" @retry-sections="loadSections" />

          <CourseCapacityPanel v-else-if="tab === 'capacity' && canReview" :course-id="course.id" :manage="canManage" :admin="admin" :archived="!!course.archivedAt" @denied="recover" />

          <section v-else-if="tab === 'groups' && canReview" class="md-card lw-card" aria-labelledby="course-groups-title">
            <div class="section-header">
              <h2 id="course-groups-title">小组</h2>
              <button v-if="canManage" type="button" class="filled-button small" data-testid="group-create" @click="groupOpen = true">新建小组</button>
            </div>
            <AsyncStateView :state="groups" empty-text="还没有小组。" @retry="loadGroups">
              <template #success="{ data }">
                <DataTable :columns="groupColumns" :rows="isAssistant ? data.filter(directory.includesGroup) : data" aria-label="课程小组" empty-text="当前负责班级内没有可管理的小组。">
                  <template #members="{ row }">{{ groupMembersText(row) }}</template>
                  <template #projectId="{ row }"><code class="lw-mono">{{ shortId(row.projectId) }}</code></template>
                </DataTable>
              </template>
            </AsyncStateView>
          </section>

          <section v-else-if="tab === 'sections' && canReview" class="md-card lw-card" aria-labelledby="course-sections-title">
            <div class="section-header">
              <h2 id="course-sections-title">分班</h2>
              <form v-if="canManage" class="section-create" @submit.prevent="createSection">
                <label class="lw-field" for="course-section-name"><span class="lw-field-label">班级名称</span><input id="course-section-name" v-model.trim="sectionName" class="text-input" name="name" required data-testid="section-name" /></label>
                <button type="submit" class="filled-button small" :disabled="sectionSubmitting" data-testid="section-submit">新建班级</button>
              </form>
            </div>
            <AsyncStateView :state="sections" empty-text="还没有分班。" @retry="loadSections">
              <template #success="{ data }">
                <DataTable :columns="sectionColumns" :rows="data" aria-label="课程分班">
                  <template #students="{ row }">{{ sectionStudents.get(row.id) ?? 0 }}</template>
                  <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
                </DataTable>
              </template>
            </AsyncStateView>
          </section>

          <section v-else-if="tab === 'invite' && canManage" class="md-card lw-card" aria-labelledby="course-invite-title">
            <h2 id="course-invite-title">邀请码</h2>
            <p class="lw-hint">把邀请链接和邀请码分别发给学生。邀请码只在生成时显示一次；重置后旧码失效。</p>
            <AsyncStateView :state="invite" empty-text="暂无邀请信息。" @retry="loadInvite">
              <template #success="{ data }">
                <div class="invite-state">
                  <p data-testid="invite-enabled">邀请码：{{ data.enabled ? '已开启' : '未开启' }}<span v-if="data.hasCode">（已生成）</span></p>
                  <div v-if="data.enabled && data.hasCode" class="lw-secret">
                    <code data-testid="invite-link">{{ inviteLink }}</code>
                    <CopyButton :text="inviteLink" label="复制邀请链接" aria-label="复制邀请链接" />
                  </div>
                  <div v-if="newInviteCode" class="lw-secret" data-testid="invite-code">
                    新邀请码：<code>{{ newInviteCode }}</code>
                    <CopyButton :text="newInviteCode" label="复制邀请码" aria-label="复制邀请码" />
                  </div>
                  <div v-if="canManage" class="lw-actions">
                    <button type="button" class="filled-button small" :disabled="inviteBusy" data-testid="invite-toggle" @click="toggleInvite(!data.enabled)">
                      {{ data.enabled ? '停用邀请码' : '开启邀请码' }}
                    </button>
                    <button v-if="data.enabled && data.hasCode" type="button" class="text-button small" :disabled="inviteBusy" data-testid="invite-reset" @click="toggleInvite(true)">重置邀请码</button>
                  </div>
                </div>
              </template>
            </AsyncStateView>
          </section>

          <section v-else-if="tab === 'roster' && canManage" class="md-card lw-card" aria-labelledby="course-roster-title">
            <h2 id="course-roster-title">名单导入</h2>
            <p class="lw-hint">每行一个学生：<code class="lw-mono">学号,姓名,班级,角色</code>。首行表头可省略。已有账号直接加入，未注册的学号进入待加入名单，首次登录时自动加入。</p>
            <form class="lw-form" novalidate @submit.prevent="importRoster">
              <label class="lw-field lw-field--wide">
                <span class="lw-field-label">CSV 内容</span>
                <textarea v-model="rosterCsv" class="text-input roster-textarea" rows="8" placeholder="2023001,张三,一班,student" data-testid="roster-csv"></textarea>
              </label>
              <div class="lw-actions">
                <button type="submit" class="filled-button" :disabled="rosterSubmitting || !rosterCsv.trim()" data-testid="roster-submit">导入名单</button>
              </div>
            </form>
            <div v-if="rosterResult" class="roster-result" data-testid="roster-result">
              导入完成：直接加入 {{ rosterResult.imported }} 人，待加入 {{ rosterResult.pending }} 人，新建班级 {{ rosterResult.sections }} 个。
            </div>
          </section>
        </div>
      </template>
    </AsyncStateView>

    <FormDialog :open="copyOpen" title="复制课程" :busy="copyBusy" @close="copyOpen = false">
      <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" :retryable="false" />
      <p class="lw-hint">复制实验、Release 草稿、评分设置和模板引用；不复制成员、提交和成绩。</p>
      <label class="lw-field">
        <span class="lw-field-label">新课程名称</span>
        <input v-model.trim="copyForm.name" class="text-input" data-testid="copy-name" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">新学期</span>
        <input v-model.trim="copyForm.term" class="text-input" data-testid="copy-term" />
      </label>
      <template #actions>
        <button type="button" class="text-button" @click="copyOpen = false">取消</button>
        <button type="button" class="filled-button" :disabled="copyBusy" data-testid="copy-submit" @click="copyCourse">复制</button>
      </template>
    </FormDialog>


    <FormDialog :open="groupOpen" title="新建小组" :busy="groupBusy" @close="groupOpen = false">
      <label class="lw-field">
        <span class="lw-field-label">小组名称</span>
        <input v-model.trim="groupForm.name" class="text-input" data-testid="group-name" />
      </label>
      <ProjectPicker v-model="groupForm.projectId" owner-only label="小组项目（需为所有者）" test-id="group-project" />
      <fieldset class="lw-form" data-testid="group-members">
        <legend>课程学生</legend>
        <label v-for="student in students" :key="student.id">
          <input v-model="groupForm.members" type="checkbox" :value="student.id" /> {{ memberName(student) }}
        </label>
        <p v-if="!students.length">请先邀请学生加入课程。</p>
      </fieldset>
      <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" :retryable="false" />
      <template #actions>
        <button type="button" class="text-button" @click="groupOpen = false">取消</button>
        <button type="button" class="filled-button" :disabled="groupBusy || !groupForm.projectId || !groupForm.name || !groupForm.members.length" data-testid="group-submit" @click="createGroup">创建</button>
      </template>
    </FormDialog>

    <FormDialog :open="forceOpen" title="强制升级" :busy="forceBusy" @close="forceOpen = false">
      <p class="lw-hint">把课程内所有作业重建到指定 Release。执行时间必须不早于 24 小时后，平台会通知学生。</p>
      <DiagnosticBanner v-if="upgradeDiagnostic" :diagnostic="upgradeDiagnostic" @retry="loadUpgradeChoices" />
      <label class="lw-field">
        <span class="lw-field-label">目标实验版本</span>
        <select v-model="forceForm.releaseId" class="text-input" data-testid="force-release">
          <option value="" disabled>{{ loadingChoices ? '读取版本…' : '请选择实验和目标版本' }}</option>
          <option v-for="choice in releaseChoices" :key="choice.id" :value="choice.id">{{ choice.label }}</option>
        </select>
        <span v-if="!loadingChoices && !upgradeDiagnostic && !releaseChoices.length" class="lw-hint">本课程尚未发布任何实验版本。</span>
      </label>
      <label class="lw-field">
        <span class="lw-field-label">执行时间（{{ localZone }}，至少 24 小时后）</span>
        <AppDateTimePicker v-model="forceForm.executeAt" data-testid="force-execute-at" />
      </label>
      <span v-if="forceError" role="alert" class="lw-form-error" data-testid="force-error">{{ forceError }}</span>
      <template #actions>
        <button type="button" class="text-button" @click="forceOpen = false">取消</button>
        <button type="button" class="filled-button" :disabled="forceBusy || !releaseChoices.length" data-testid="force-submit" @click="forceUpgrade">确定</button>
      </template>
    </FormDialog>

    <ConfirmDialog
      :open="archiveConfirm"
      title="归档课程"
      description="归档后课程变为只读，平台会删除全部学生环境，但保留提交与成绩。此操作不可撤销。"
      confirm-text="归档"
      severity="error"
      @confirm="runArchive"
      @cancel="archiveConfirm = false"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, onScopeDispose, ref, watch } from 'vue'
import CourseMembersPanel from './components/CourseMembersPanel.vue'
import CourseCapacityPanel from './components/CourseCapacityPanel.vue'
import CopyButton from '@/components/common/CopyButton.vue'
import ProjectPicker from './components/ProjectPicker.vue'
import { localZone, toInstant, useCollection } from './teaching'
import { RouterLink, useRoute, useRouter } from 'vue-router'
import {
  experimentArchiveCourse,
  experimentCopyCourse,
  experimentCreateGroup,
  experimentCreateSection,
  experimentForceUpgrade,
  experimentGetCourse,
  experimentGetInvite,
  experimentImportRoster,
  experimentList,
  experimentListGroups,
  experimentListReleases,
  experimentListSections,
  experimentSetInvite,
} from '@labweaver/client-sdk'
import type { Course, Group } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import AppDateTimePicker from '@/components/form/AppDateTimePicker.vue'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { collectCursorPages } from '@/utils/cursorPagination'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { COURSE_ROLE_LABEL, memberName, studentDirectory } from './labels'
import { useCourseRole } from './useCourseRole'

const route = useRoute()
const router = useRouter()
const courseId = computed(() => (typeof route.params.courseId === 'string' ? route.params.courseId : null))
const { isTeacher, isAssistant, canReview, admin, ownMember, sectionIds, members: roster, students, roleState, load: loadRole, onScopeChanged } = useCourseRole(() => courseId.value)
const inviteLink = computed(() => `${location.origin}/experiments/courses?join=${courseId.value}`)
const canManage = computed(() => isTeacher.value && !!course.value && !course.value.archivedAt)
const notice = ref('')
let generation = 0
onScopeDispose(() => { generation++ })

const courseState = ref<AsyncState<Course>>({ kind: 'idle' })
const course = ref<Course | null>(null)
const { state: groups, load: loadGroups, reset: resetGroups } = useCollection(cursor => experimentListGroups({ path: { id: courseId.value! }, query: { limit: 100, cursor } }), 'COURSE_GROUPS_FAILED', '小组')
const { state: sections, items: sectionList, load: loadSections, reset: resetSections } = useCollection(cursor => experimentListSections({ path: { id: courseId.value! }, query: { limit: 100, cursor } }), 'COURSE_SECTIONS_FAILED', '班级')
const assignedClasses = computed(() => {
  if (!sectionIds.value.length) return '未分班'
  if (sections.value.kind === 'loading') return '正在读取…'
  return sectionList.value.filter(s => sectionIds.value.includes(s.id)).map(s => s.name).join('、') || '请刷新班级信息'
})
const sectionStudents = computed(() => {
  const counts = new Map<string, number>()
  for (const student of students.value) {
    for (const id of student.sectionIds ?? []) counts.set(id, (counts.get(id) ?? 0) + 1)
  }
  return counts
})
const invite = ref<AsyncState<{ enabled: boolean; hasCode: boolean; code?: string | null }>>({ kind: 'idle' })
const actionDiagnostic = ref<DiagnosticViewModel | null>(null)
const tab = ref<'overview' | 'members' | 'groups' | 'sections' | 'invite' | 'roster' | 'capacity'>('overview')

const copyOpen = ref(false)
const copyBusy = ref(false)
const copyForm = ref({ name: '', term: '' })
const groupOpen = ref(false)
const groupBusy = ref(false)
const groupForm = ref({ name: '', projectId: '', members: [] as string[] })
const forceOpen = ref(false)
const forceBusy = ref(false)
const forceForm = ref({ releaseId: '', executeAt: '' })
const forceError = ref('')
const archiveConfirm = ref(false)
const sectionName = ref('')
const sectionSubmitting = ref(false)
const newInviteCode = ref<string | null>(null)
const inviteBusy = ref(false)
const rosterCsv = ref('')
const rosterSubmitting = ref(false)
const rosterResult = ref<{ imported: number; pending: number; sections: number } | null>(null)

const groupColumns: DataTableColumn[] = [
  { key: 'name', title: '小组' },
  { key: 'members', title: '成员' },
  { key: 'projectId', title: '项目' },
]
const sectionColumns: DataTableColumn[] = [
  { key: 'name', title: '班级' },
  { key: 'students', title: '学生人数' },
  { key: 'createdAt', title: '创建时间' },
]

const visibleTabs = computed(() => {
  const tabs: { id: typeof tab.value; label: string }[] = [{ id: 'overview', label: '概览' }]
  if (canReview.value) {
    tabs.push(
      { id: 'members', label: '成员' },
      { id: 'groups', label: '小组' },
      { id: 'sections', label: '分班' },
    )
  }
  if (canManage.value) tabs.push({ id: 'invite', label: '邀请码' }, { id: 'roster', label: '名单导入' })
  if (canReview.value) tabs.push({ id: 'capacity', label: '并发与预留' })
  return tabs
})

const directory = computed(() => studentDirectory(students.value))
function groupMembersText(group: Group) {
  return group.members.map(directory.value.display).join('、') || '—'
}

async function loadCourse() {
  const id = courseId.value
  const current = generation
  if (!id) {
    courseState.value = { kind: 'error', diagnostic: makeDiagnostic('COURSE_ID_MISSING', '缺少课程 ID。', false) }
    return
  }
  courseState.value = { kind: 'loading', message: '加载课程…' }
  const result = await experimentGetCourse({ path: { id } })
  if (courseId.value !== id || current !== generation) return
  if (result.error) {
    courseState.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'COURSE_LOAD_FAILED', '加载课程失败。') }
    return
  }
  course.value = result.data
  courseState.value = { kind: 'success', data: result.data }
}

async function loadInvite() {
  const id = courseId.value
  const current = generation
  if (!id) return
  invite.value = { kind: 'loading' }
  const result = await experimentGetInvite({ path: { id } })
  if (current !== generation || !canManage.value) return
  invite.value = result.error
    ? { kind: 'error', diagnostic: diagnosticFromError(result.error, 'COURSE_INVITE_FAILED', '加载邀请码失败。') }
    : { kind: 'success', data: result.data }
}

async function loadAll() {
  const current = ++generation
  clearPrivateData()
  course.value = null
  await Promise.all([loadCourse(), loadRole()])
  if (current !== generation) return
  if (!course.value || roleState.value.kind !== 'success') {
    course.value = null
    tab.value = 'overview'
    return
  }
  if (!visibleTabs.value.some(t => t.id === tab.value)) tab.value = 'overview'
  await Promise.all([canReview.value && loadGroups(), canReview.value && loadSections(), canManage.value && loadInvite()])
}
async function reloadMembers(message: string) {
  const current = loadAll()
  const request = generation
  await current
  if (generation === request && course.value) notice.value = message
}
function leaveCourse() {
  clearPrivateData()
  course.value = null
  void router.push('/experiments/courses')
}
async function recover(diagnostic: DiagnosticViewModel) {
  tab.value = 'overview'
  const current = loadAll()
  const request = generation
  await current
  if (generation === request && course.value) actionDiagnostic.value = { ...diagnostic, nextStep: '已重新读取课程权限。请核对可见班级和成员，再决定是否重试。' }
}

function handleDenied(error: DiagnosticViewModel) {
  if (error.status !== 403 && error.status !== 404) return false
  void recover(error)
  return true
}
watch(actionDiagnostic, diagnostic => {
  if (diagnostic && tab.value !== 'overview') handleDenied(diagnostic)
})
async function createGroup() {
  const id = courseId.value
  if (!id || !groupForm.value.name.trim() || !groupForm.value.projectId.trim()) return
  groupBusy.value = true
  try {
    const members = students.value.filter(student => groupForm.value.members.includes(student.id)).map(({ issuer, subjectId }) => ({ issuer, subjectId }))
    const result = await experimentCreateGroup({
      path: { id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { name: groupForm.value.name.trim(), projectId: groupForm.value.projectId.trim(), members },
    })
    if (id !== courseId.value || !canManage.value) return
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'COURSE_GROUP_FAILED', '新建小组失败。')
      return
    }
    groupOpen.value = false
    groupForm.value = { name: '', projectId: '', members: [] }
    await loadGroups()
  } finally {
    groupBusy.value = false
  }
}

async function createSection() {
  const id = courseId.value
  if (!id || !sectionName.value.trim()) return
  sectionSubmitting.value = true
  try {
    const result = await experimentCreateSection({
      path: { id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { name: sectionName.value.trim() },
    })
    if (id !== courseId.value || !canManage.value) return
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'COURSE_SECTION_FAILED', '新建班级失败。')
      return
    }
    sectionName.value = ''
    actionDiagnostic.value = null
    await loadSections()
  } finally {
    sectionSubmitting.value = false
  }
}

async function toggleInvite(enabled: boolean) {
  const id = courseId.value
  if (!id) return
  const current = generation
  inviteBusy.value = true
  try {
    const result = await experimentSetInvite({
      path: { id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { enabled, reset: enabled },
    })
    if (current !== generation || !canManage.value) return
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'COURSE_INVITE_FAILED', '修改邀请码失败。')
      return
    }
    newInviteCode.value = result.data.code ?? null
    invite.value = { kind: 'success', data: result.data }
    if (course.value) course.value.inviteEnabled = result.data.enabled
    actionDiagnostic.value = null
  } finally {
    inviteBusy.value = false
  }
}
async function importRoster() {
  const id = courseId.value
  if (!id || !rosterCsv.value.trim()) return
  rosterSubmitting.value = true
  rosterResult.value = null
  try {
    const result = await experimentImportRoster({
      path: { id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { csv: rosterCsv.value },
    })
    if (id !== courseId.value || !canManage.value) return
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'COURSE_ROSTER_FAILED', '名单导入失败。')
      return
    }
    await loadAll()
    if (id === courseId.value && canManage.value) rosterResult.value = result.data
  } finally {
    rosterSubmitting.value = false
  }
}

const releaseChoices = ref<{ id: string; label: string }[]>([])
const loadingChoices = ref(false)
const upgradeDiagnostic = ref<DiagnosticViewModel | null>(null)
async function loadUpgradeChoices() {
  loadingChoices.value = true
  releaseChoices.value = []
  upgradeDiagnostic.value = null
  try {
    const experiments = await collectCursorPages(cursor => experimentList({ query: { limit: 100, cursor } }))
    for (const experiment of experiments.items) {
      if (!forceOpen.value) return
      if (experiment.courseId !== courseId.value) continue
      const page = await collectCursorPages(cursor => experimentListReleases({ path: { id: experiment.id }, query: { limit: 100, cursor } }))
      if (!forceOpen.value || experiment.courseId !== courseId.value) return
      for (const release of page.items) releaseChoices.value.push({ id: release.id, label: `${experiment.title} · v${release.version} · ${release.snapshot.title}` })
    }
  } catch (error) {
    upgradeDiagnostic.value = diagnosticFromError(error, 'COURSE_VERSIONS_FAILED', '加载实验版本失败。')
  } finally {
    loadingChoices.value = false
  }
}
function openForceUpgrade() {
  forceForm.value = { releaseId: '', executeAt: '' }
  forceError.value = ''
  forceOpen.value = true
  void loadUpgradeChoices()
}
async function forceUpgrade() {
  const id = courseId.value
  if (!id) return
  forceError.value = ''
  if (!forceForm.value.releaseId.trim()) {
    forceError.value = '请选择目标实验版本。'
    return
  }
  if (!forceForm.value.executeAt) {
    forceError.value = '请选择执行时间。'
    return
  }
  const executeAt = toInstant(forceForm.value.executeAt)
  if (!executeAt || Date.parse(executeAt) < Date.now() + 24 * 3600 * 1000) {
    forceError.value = '执行时间必须不早于 24 小时后。'
    return
  }
  forceBusy.value = true
  try {
    const result = await experimentForceUpgrade({
      path: { id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { releaseId: forceForm.value.releaseId.trim(), executeAt },
    })
    if (id !== courseId.value || !canManage.value) return
    if (result.error) {
      const diagnostic = diagnosticFromError(result.error, 'COURSE_FORCE_UPGRADE_FAILED', '强制升级失败。')
      if (!handleDenied(diagnostic)) upgradeDiagnostic.value = { ...diagnostic, retryable: false }
      return
    }
    forceOpen.value = false
    actionDiagnostic.value = { ...makeDiagnostic('COURSE_FORCE_UPGRADE_OK', `已安排 ${result.data.assignments} 个作业在 ${formatTimestamp(result.data.executeAt)} 升级。`, false), retryable: false }
  } finally {
    forceBusy.value = false
  }
}

async function copyCourse() {
  const id = courseId.value
  if (!id) return
  copyBusy.value = true
  try {
    const result = await experimentCopyCourse({
      path: { id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { name: copyForm.value.name.trim() || null, term: copyForm.value.term.trim() || null },
    })
    if (id !== courseId.value || !canManage.value) return
    if (result.error) {
      const diagnostic = diagnosticFromError(result.error, 'COURSE_COPY_FAILED', '复制课程失败。')
      if (!handleDenied(diagnostic)) actionDiagnostic.value = diagnostic
      return
    }
    copyOpen.value = false
    router.push(`/experiments/courses/${result.data.id}`)
  } finally {
    copyBusy.value = false
  }
}

async function runArchive() {
  const id = courseId.value
  archiveConfirm.value = false
  if (!id) return
  const result = await experimentArchiveCourse({ path: { id }, headers: { 'Idempotency-Key': idempotencyKey() } })
  if (id !== courseId.value || !canManage.value) return
  if (result.error) {
    const diagnostic = diagnosticFromError(result.error, 'COURSE_ARCHIVE_FAILED', '归档课程失败。')
    if (!handleDenied(diagnostic)) actionDiagnostic.value = diagnostic
    return
  }
  await loadAll()
}

function clearPrivateData() {
  actionDiagnostic.value = null
  notice.value = ''
  resetGroups()
  resetSections()
  copyForm.value = { name: '', term: '' }
  forceForm.value = { releaseId: '', executeAt: '' }
  releaseChoices.value = []
  upgradeDiagnostic.value = null
  newInviteCode.value = null
  invite.value = { kind: 'idle' }
  forceOpen.value = copyOpen.value = groupOpen.value = archiveConfirm.value = false
  rosterCsv.value = sectionName.value = ''
  rosterResult.value = null
  groupForm.value = { name: '', projectId: '', members: [] }
}
onScopeChanged(loadAll)
watch(courseId, () => {
  tab.value = 'overview'
  void loadAll()
}, { immediate: true })
</script>

<style scoped>
.course-detail { display: grid; gap: var(--space-4); }
.section-header { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-3); margin-bottom: var(--space-3); }
.section-header h2 { font: var(--md-sys-title-medium); margin-right: auto; }
.section-create { display: flex; flex-wrap: wrap; align-items: end; gap: var(--space-2); }
.course-detail, .lw-page { grid-template-columns: minmax(0, 1fr); }
.course-overview { display: grid; grid-template-columns: repeat(auto-fill, minmax(220px, 1fr)); gap: var(--space-3); }
.course-overview dt { font: var(--md-sys-label-medium); color: var(--md-sys-color-on-surface-variant); }
.course-overview dd { margin: 0; font: var(--md-sys-body-medium); }
.invite-state { display: grid; gap: var(--space-3); min-inline-size: 0; }
.roster-textarea { font-family: var(--md-sys-font-family-mono); }
.roster-result { margin-top: var(--space-3); padding: var(--space-3); border-radius: var(--md-sys-shape-medium); background: var(--md-sys-color-secondary-container); }
</style>