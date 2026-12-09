<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1 data-testid="course-title">{{ course?.name ?? '课程' }}</h1>
      <p>课程概览、成员与小组、分班、邀请码和名单导入。教师与助教可以管理成员和成绩；学生只读并进入实验。</p>
    </header>

    <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" />

    <AsyncStateView :state="courseState" empty-text="课程不存在。" @retry="loadAll">
      <template #success="{ data: loaded }">
        <div v-if="course && loaded.id === course.id" class="course-detail">
          <nav class="lw-tabs" role="tablist" aria-label="课程页签">
            <button
              v-for="t in visibleTabs"
              :key="t.id"
              type="button"
              role="tab"
              class="lw-tab"
              :class="{ active: tab === t.id }"
              :aria-selected="tab === t.id"
              :data-testid="`course-tab-${t.id}`"
              @click="tab = t.id"
            >{{ t.label }}</button>
          </nav>

          <section v-if="tab === 'overview'" class="md-card lw-card" aria-labelledby="course-overview-title">
            <h2 id="course-overview-title">概览</h2>
            <dl class="course-overview">
              <div><dt>学期</dt><dd>{{ course.term ?? '—' }}</dd></div>
              <div><dt>状态</dt><dd>{{ course.archivedAt ? `已归档（${formatTimestamp(course.archivedAt)}）` : '进行中' }}</dd></div>
              <div><dt>并发上限</dt><dd>{{ course.concurrencyCap }}</dd></div>
              <div><dt>小组人数</dt><dd>{{ course.groupMin == null && course.groupMax == null ? '不限' : `${course.groupMin ?? '?'} – ${course.groupMax ?? '?'}` }}</dd></div>
              <div><dt>邀请码</dt><dd>{{ course.inviteEnabled ? '已开启' : '未开启' }}</dd></div>
              <div><dt>付款项目</dt><dd><code class="lw-mono">{{ shortId(course.billingProjectId) }}</code></dd></div>
              <div v-if="course.organizationId"><dt>所属组织</dt><dd><code class="lw-mono">{{ shortId(course.organizationId) }}</code></dd></div>
            </dl>
            <div class="lw-actions">
              <RouterLink class="outlined-button" :to="`/experiments/experiments?courseId=${course.id}`" data-testid="course-experiments-link">查看课程实验</RouterLink>
              <template v-if="isStaff && !course.archivedAt">
                <button type="button" class="text-button" data-testid="course-copy" @click="copyOpen = true">复制课程</button>
                <button type="button" class="text-button" data-testid="course-force-upgrade" @click="openForceUpgrade">强制升级</button>
                <button type="button" class="danger-button" data-testid="course-archive" @click="archiveConfirm = true">归档课程</button>
              </template>
            </div>
          </section>

          <section v-else-if="tab === 'members'" class="md-card lw-card" aria-labelledby="course-members-title">
            <div class="section-header">
              <h2 id="course-members-title">成员</h2>
              <button v-if="isStaff" type="button" class="filled-button small" data-testid="member-add" @click="openMember">添加成员</button>
            </div>
            <AsyncStateView :state="members" empty-text="还没有成员。" @retry="loadMembers">
              <template #success="{ data }">
                <DataTable :columns="memberColumns" :rows="data" aria-label="课程成员">
                  <template #subjectId="{ row }"><code class="lw-mono">{{ row.subjectId }}</code></template>
                  <template #role="{ row }">{{ COURSE_ROLE_LABEL[row.role] ?? row.role }}</template>
                  <template #actions="{ row }">
                    <button v-if="isStaff" type="button" class="text-button small" :data-testid="`member-promote-${row.id}`" @click="setRole(row, 'teacher')">设为教师</button>
                  </template>
                </DataTable>
              </template>
            </AsyncStateView>
          </section>

          <section v-else-if="tab === 'groups'" class="md-card lw-card" aria-labelledby="course-groups-title">
            <div class="section-header">
              <h2 id="course-groups-title">小组</h2>
              <button v-if="isStaff" type="button" class="filled-button small" data-testid="group-create" @click="groupOpen = true">新建小组</button>
            </div>
            <AsyncStateView :state="groups" empty-text="还没有小组。" @retry="loadGroups">
              <template #success="{ data }">
                <DataTable :columns="groupColumns" :rows="data" aria-label="课程小组">
                  <template #members="{ row }">{{ groupMembersText(row) }}</template>
                  <template #projectId="{ row }"><code class="lw-mono">{{ shortId(row.projectId) }}</code></template>
                </DataTable>
              </template>
            </AsyncStateView>
          </section>

          <section v-else-if="tab === 'sections'" class="md-card lw-card" aria-labelledby="course-sections-title">
            <div class="section-header">
              <h2 id="course-sections-title">分班</h2>
              <form v-if="isStaff" class="section-create" @submit.prevent="createSection">
                <input v-model.trim="sectionName" class="text-input" placeholder="班级名称" data-testid="section-name" />
                <button type="submit" class="filled-button small" :disabled="sectionSubmitting" data-testid="section-submit">新建班级</button>
              </form>
            </div>
            <AsyncStateView :state="sections" empty-text="还没有分班。" @retry="loadSections">
              <template #success="{ data }">
                <DataTable :columns="sectionColumns" :rows="data" aria-label="课程分班">
                  <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
                </DataTable>
              </template>
            </AsyncStateView>
          </section>

          <section v-else-if="tab === 'invite'" class="md-card lw-card" aria-labelledby="course-invite-title">
            <h2 id="course-invite-title">邀请码</h2>
            <p class="lw-hint">学生凭邀请码自行加入课程。邀请码只在生成时显示一次，平台仅保存其 SHA-256，无法找回。</p>
            <AsyncStateView :state="invite" empty-text="暂无邀请信息。" @retry="loadInvite">
              <template #success="{ data }">
                <div class="invite-state">
                  <p data-testid="invite-enabled">邀请码：{{ data.enabled ? '已开启' : '未开启' }}<span v-if="data.hasCode">（已生成）</span></p>
                  <p v-if="newInviteCode" class="invite-code" data-testid="invite-code">新邀请码：<code class="lw-mono">{{ newInviteCode }}</code></p>
                  <div v-if="isStaff" class="lw-actions">
                    <button type="button" class="filled-button small" :disabled="inviteBusy" data-testid="invite-toggle" @click="toggleInvite(!data.enabled)">
                      {{ data.enabled ? '停用邀请码' : '开启邀请码' }}
                    </button>
                    <button v-if="data.enabled && data.hasCode" type="button" class="text-button small" :disabled="inviteBusy" data-testid="invite-reset" @click="resetInvite">重置邀请码</button>
                  </div>
                </div>
              </template>
            </AsyncStateView>
          </section>

          <section v-else-if="tab === 'roster'" class="md-card lw-card" aria-labelledby="course-roster-title">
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

    <FormDialog :open="memberOpen" title="添加成员" :busy="memberBusy" @close="memberOpen = false">
      <label class="lw-field">
        <span class="lw-field-label">Issuer</span>
        <input v-model.trim="memberForm.issuer" class="text-input" placeholder="例如 keycloak" data-testid="member-issuer" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">Subject ID</span>
        <input v-model.trim="memberForm.subjectId" class="text-input lw-mono" data-testid="member-subject" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">角色</span>
        <AppSelect v-model="memberForm.role" data-testid="member-role">
          <option value="student">学生</option>
          <option value="assistant">助教</option>
          <option value="teacher">教师</option>
        </AppSelect>
      </label>
      <template #actions>
        <button type="button" class="text-button" @click="memberOpen = false">取消</button>
        <button type="button" class="filled-button" :disabled="memberBusy" data-testid="member-submit" @click="addMember">添加</button>
      </template>
    </FormDialog>

    <FormDialog :open="groupOpen" title="新建小组" :busy="groupBusy" @close="groupOpen = false">
      <label class="lw-field">
        <span class="lw-field-label">小组名称</span>
        <input v-model.trim="groupForm.name" class="text-input" data-testid="group-name" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">项目 ID</span>
        <input v-model.trim="groupForm.projectId" class="text-input lw-mono" data-testid="group-project" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">成员（每行 学号）</span>
        <textarea v-model="groupForm.members" class="text-input" rows="4" data-testid="group-members"></textarea>
        <span class="lw-hint">每行一个学生学号，作为 subjectId 加入小组。</span>
      </label>
      <template #actions>
        <button type="button" class="text-button" @click="groupOpen = false">取消</button>
        <button type="button" class="filled-button" :disabled="groupBusy" data-testid="group-submit" @click="createGroup">创建</button>
      </template>
    </FormDialog>

    <FormDialog :open="forceOpen" title="强制升级" :busy="forceBusy" @close="forceOpen = false">
      <p class="lw-hint">把课程内所有作业重建到指定 Release。执行时间必须不早于 24 小时后，平台会通知学生。</p>
      <label class="lw-field">
        <span class="lw-field-label">目标 Release ID</span>
        <input v-model.trim="forceForm.releaseId" class="text-input lw-mono" data-testid="force-release" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">执行时间</span>
        <AppDateTimePicker v-model="forceForm.executeAt" data-testid="force-execute-at" />
      </label>
      <span v-if="forceError" class="lw-form-error" data-testid="force-error">{{ forceError }}</span>
      <template #actions>
        <button type="button" class="text-button" @click="forceOpen = false">取消</button>
        <button type="button" class="filled-button" :disabled="forceBusy" data-testid="force-submit" @click="forceUpgrade">确定</button>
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
import { computed, onMounted, ref } from 'vue'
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
  experimentListGroups,
  experimentListMembers,
  experimentListSections,
  experimentSetInvite,
  experimentSetMember,
} from '@labweaver/client-sdk'
import type { Course, CourseMember, CourseRole, Group, Section } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import AppDateTimePicker from '@/components/form/AppDateTimePicker.vue'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { readCursorPage } from '@/utils/cursorPagination'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { COURSE_ROLE_LABEL } from './labels'
import { useCourseRole } from './useCourseRole'

const route = useRoute()
const router = useRouter()
const courseId = computed(() => (typeof route.params.courseId === 'string' ? route.params.courseId : null))
const { isStaff, load: loadRole } = useCourseRole(() => courseId.value)

const courseState = ref<AsyncState<Course>>({ kind: 'idle' })
const course = ref<Course | null>(null)
const members = ref<AsyncState<CourseMember[]>>({ kind: 'idle' })
const groups = ref<AsyncState<Group[]>>({ kind: 'idle' })
const sections = ref<AsyncState<Section[]>>({ kind: 'idle' })
const invite = ref<AsyncState<{ enabled: boolean; hasCode: boolean; code?: string | null }>>({ kind: 'idle' })
const actionDiagnostic = ref<DiagnosticViewModel | null>(null)
const tab = ref<'overview' | 'members' | 'groups' | 'sections' | 'invite' | 'roster'>('overview')

const copyOpen = ref(false)
const copyBusy = ref(false)
const copyForm = ref({ name: '', term: '' })
const memberOpen = ref(false)
const memberBusy = ref(false)
const memberForm = ref<{ issuer: string; subjectId: string; role: CourseRole }>({ issuer: '', subjectId: '', role: 'student' })
const groupOpen = ref(false)
const groupBusy = ref(false)
const groupForm = ref({ name: '', projectId: '', members: '' })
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

const memberColumns: DataTableColumn[] = [
  { key: 'subjectId', title: '学号 / Subject' },
  { key: 'role', title: '角色' },
  { key: 'actions', title: '操作' },
]
const groupColumns: DataTableColumn[] = [
  { key: 'name', title: '小组' },
  { key: 'members', title: '成员' },
  { key: 'projectId', title: '项目' },
]
const sectionColumns: DataTableColumn[] = [
  { key: 'name', title: '班级' },
  { key: 'createdAt', title: '创建时间' },
]

const visibleTabs = computed(() => {
  const tabs: { id: typeof tab.value; label: string }[] = [{ id: 'overview', label: '概览' }]
  if (isStaff.value) {
    tabs.push(
      { id: 'members', label: '成员' },
      { id: 'groups', label: '小组' },
      { id: 'sections', label: '分班' },
      { id: 'invite', label: '邀请码' },
      { id: 'roster', label: '名单导入' },
    )
  }
  return tabs
})

function groupMembersText(group: { members: { subjectId: string }[] }): string {
  return group.members.map((m) => m.subjectId).join('、') || '—'
}

async function loadCourse() {
  const id = courseId.value
  if (!id) {
    courseState.value = { kind: 'error', diagnostic: makeDiagnostic('COURSE_ID_MISSING', '缺少课程 ID。', false) }
    return
  }
  courseState.value = { kind: 'loading', message: '加载课程…' }
  const result = await experimentGetCourse({ path: { id } })
  if (result.error) {
    courseState.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'COURSE_LOAD_FAILED', '加载课程失败。') }
    return
  }
  course.value = result.data
  courseState.value = { kind: 'success', data: result.data }
}

async function loadMembers() {
  const id = courseId.value
  if (!id) return
  members.value = { kind: 'loading' }
  try {
    const page = await readCursorPage((cursor) => experimentListMembers({ path: { id }, query: { limit: 100, ...(cursor ? { cursor } : {}) } }))
    members.value = page.items.length > 0 ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    members.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'COURSE_MEMBERS_FAILED', '加载成员失败。') }
  }
}
async function loadGroups() {
  const id = courseId.value
  if (!id) return
  groups.value = { kind: 'loading' }
  try {
    const page = await readCursorPage((cursor) => experimentListGroups({ path: { id }, query: { limit: 100, ...(cursor ? { cursor } : {}) } }))
    groups.value = page.items.length > 0 ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    groups.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'COURSE_GROUPS_FAILED', '加载小组失败。') }
  }
}
async function loadSections() {
  const id = courseId.value
  if (!id) return
  sections.value = { kind: 'loading' }
  try {
    const page = await readCursorPage((cursor) => experimentListSections({ path: { id }, query: { limit: 100, ...(cursor ? { cursor } : {}) } }))
    sections.value = page.items.length > 0 ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    sections.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'COURSE_SECTIONS_FAILED', '加载分班失败。') }
  }
}
async function loadInvite() {
  const id = courseId.value
  if (!id) return
  invite.value = { kind: 'loading' }
  const result = await experimentGetInvite({ path: { id } })
  invite.value = result.error
    ? { kind: 'error', diagnostic: diagnosticFromError(result.error, 'COURSE_INVITE_FAILED', '加载邀请码失败。') }
    : { kind: 'success', data: result.data }
}

async function loadAll() {
  await loadCourse()
  await loadRole()
  if (isStaff.value) {
    await Promise.all([loadMembers(), loadGroups(), loadSections(), loadInvite()])
  }
}

function openMember() {
  memberForm.value = { issuer: '', subjectId: '', role: 'student' }
  memberOpen.value = true
}
async function addMember() {
  const id = courseId.value
  if (!id || !memberForm.value.issuer.trim() || !memberForm.value.subjectId.trim()) return
  memberBusy.value = true
  try {
    const result = await experimentSetMember({
      path: { id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { issuer: memberForm.value.issuer.trim(), subjectId: memberForm.value.subjectId.trim(), role: memberForm.value.role },
    })
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'COURSE_MEMBER_FAILED', '添加成员失败。')
      return
    }
    memberOpen.value = false
    await loadMembers()
  } finally {
    memberBusy.value = false
  }
}
async function setRole(member: CourseMember, role: CourseRole) {
  const id = courseId.value
  if (!id) return
  const result = await experimentSetMember({
    path: { id },
    headers: { 'Idempotency-Key': idempotencyKey() },
    body: { issuer: member.issuer, subjectId: member.subjectId, role },
  })
  actionDiagnostic.value = result.error ? diagnosticFromError(result.error, 'COURSE_MEMBER_FAILED', '修改成员角色失败。') : null
  if (!result.error) await loadMembers()
}

async function createGroup() {
  const id = courseId.value
  if (!id || !groupForm.value.name.trim() || !groupForm.value.projectId.trim()) return
  groupBusy.value = true
  try {
    const members = groupForm.value.members.split('\n').map((s) => s.trim()).filter(Boolean).map((subjectId) => ({ issuer: 'keycloak', subjectId }))
    const result = await experimentCreateGroup({
      path: { id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { name: groupForm.value.name.trim(), projectId: groupForm.value.projectId.trim(), members },
    })
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'COURSE_GROUP_FAILED', '新建小组失败。')
      return
    }
    groupOpen.value = false
    groupForm.value = { name: '', projectId: '', members: '' }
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
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'COURSE_SECTION_FAILED', '新建班级失败。')
      return
    }
    sectionName.value = ''
    await loadSections()
  } finally {
    sectionSubmitting.value = false
  }
}

async function toggleInvite(enabled: boolean) {
  const id = courseId.value
  if (!id) return
  inviteBusy.value = true
  try {
    const result = await experimentSetInvite({
      path: { id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { enabled, reset: enabled },
    })
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'COURSE_INVITE_FAILED', '修改邀请码失败。')
      return
    }
    newInviteCode.value = result.data.code ?? null
    invite.value = { kind: 'success', data: result.data }
  } finally {
    inviteBusy.value = false
  }
}
async function resetInvite() {
  const id = courseId.value
  if (!id) return
  inviteBusy.value = true
  try {
    const result = await experimentSetInvite({
      path: { id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { enabled: true, reset: true },
    })
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'COURSE_INVITE_FAILED', '重置邀请码失败。')
      return
    }
    newInviteCode.value = result.data.code ?? null
    invite.value = { kind: 'success', data: result.data }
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
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'COURSE_ROSTER_FAILED', '名单导入失败。')
      return
    }
    rosterResult.value = result.data
    rosterCsv.value = ''
  } finally {
    rosterSubmitting.value = false
  }
}

function openForceUpgrade() {
  forceForm.value = { releaseId: '', executeAt: '' }
  forceError.value = ''
  forceOpen.value = true
}
async function forceUpgrade() {
  const id = courseId.value
  if (!id) return
  forceError.value = ''
  if (!forceForm.value.releaseId.trim()) {
    forceError.value = '请填写目标 Release ID。'
    return
  }
  if (!forceForm.value.executeAt) {
    forceError.value = '请选择执行时间。'
    return
  }
  const executeAtMs = Date.parse(forceForm.value.executeAt)
  if (Number.isNaN(executeAtMs) || executeAtMs < Date.now() + 24 * 3600 * 1000) {
    forceError.value = '执行时间必须不早于 24 小时后。'
    return
  }
  forceBusy.value = true
  try {
    const result = await experimentForceUpgrade({
      path: { id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { releaseId: forceForm.value.releaseId.trim(), executeAt: forceForm.value.executeAt },
    })
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'COURSE_FORCE_UPGRADE_FAILED', '强制升级失败。')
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
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'COURSE_COPY_FAILED', '复制课程失败。')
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
  if (result.error) {
    actionDiagnostic.value = diagnosticFromError(result.error, 'COURSE_ARCHIVE_FAILED', '归档课程失败。')
    return
  }
  await loadCourse()
}

onMounted(() => void loadAll())
</script>

<style scoped>
.course-detail { display: grid; gap: var(--space-4); }
.section-header { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-3); margin-bottom: var(--space-3); }
.section-header h2 { font: var(--md-sys-title-medium); margin-right: auto; }
.section-create { display: flex; gap: var(--space-2); }
.course-overview { display: grid; grid-template-columns: repeat(auto-fill, minmax(220px, 1fr)); gap: var(--space-3); }
.course-overview dt { font: var(--md-sys-label-medium); color: var(--md-sys-color-on-surface-variant); }
.course-overview dd { margin: 0; font: var(--md-sys-body-medium); }
.invite-code code { padding: var(--space-1) var(--space-2); border-radius: var(--md-sys-shape-small); background: var(--md-sys-color-surface-container); }
.roster-textarea { font-family: var(--md-sys-font-family-mono); }
.roster-result { margin-top: var(--space-3); padding: var(--space-3); border-radius: var(--md-sys-shape-medium); background: var(--md-sys-color-secondary-container); }
</style>