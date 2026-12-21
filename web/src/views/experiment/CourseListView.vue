<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>我的课程</h1>
      <p>通过教师分享的链接和邀请码加入课程，或打开已有课程查看实验。</p>
    </header>

    <DiagnosticBanner v-if="me.kind === 'error'" :diagnostic="me.diagnostic" @retry="loadMe()" />
    <section class="md-card lw-card" aria-labelledby="course-list-title">
      <div class="course-list-header">
        <h2 id="course-list-title">课程列表</h2>
        <label class="course-term-filter">
          <span class="lw-field-label">按学期筛选</span>
          <input v-model.trim="termFilter" class="text-input" placeholder="全部学期" data-testid="course-term-filter" />
        </label>
        <button type="button" class="text-button small" :disabled="loading" @click="load">刷新</button>
      </div>
      <AsyncStateView :state="courses" empty-text="还没有课程。可通过下方邀请链接与邀请码加入课程。" @retry="load">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="filtered(data)" aria-label="课程列表" interactive @row-click="open">
            <template #name="{ row }">
              <RouterLink :to="detailLink(row)" class="course-link" @click.stop>{{ row.name }}</RouterLink>
            </template>
            <template #term="{ row }">{{ row.term ?? '—' }}</template>
            <template #status="{ row }">
              <GcpStatusPill
                :state="row.archivedAt ? 'archived' : 'active'"
                :label="row.archivedAt ? '已归档' : '进行中'"
                size="sm"
                data-testid="course-status"
              />
            </template>
            <template #concurrencyCap="{ row }">{{ row.concurrencyCap }}</template>
            <template #group="{ row }">{{ groupText(row) }}</template>
            <template #invite="{ row }">
              <span :data-testid="`course-invite-${row.id}`">{{ row.inviteEnabled ? '已开启' : '未开启' }}</span>
            </template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>

    <section class="md-card lw-card" aria-labelledby="join-title">
      <h2 id="join-title">加入课程</h2>
      <form class="lw-form" aria-labelledby="join-title" method="post" @submit.prevent="joinCourse">
        <div class="lw-form-row">
          <div class="lw-field lw-field--wide">
            <label class="lw-field-label" for="course-link">课程邀请链接</label>
            <input id="course-link" v-model.trim="invitation" name="link" class="text-input" required autocomplete="off" spellcheck="false" autocapitalize="none" autocorrect="off" placeholder="打开教师分享的链接可自动填入" data-testid="join-link" />
          </div>
          <div class="lw-field">
            <label class="lw-field-label" for="course-code">邀请码</label>
            <input id="course-code" v-model.trim="inviteCode" name="code" class="text-input" required autocomplete="off" autocorrect="off" autocapitalize="none" spellcheck="false" data-testid="join-code" />
          </div>
          <button type="submit" class="filled-button" :disabled="joining || me.kind !== 'success' || loading" data-testid="join-course">{{ joining ? '加入中…' : '加入课程' }}</button>
        </div>
        <DiagnosticBanner v-if="joinDiagnostic" :diagnostic="joinDiagnostic" :retryable="false" />
      </form>
    </section>

    <section v-if="isTeacher" class="md-card lw-card" aria-labelledby="course-create-title">
      <h2 id="course-create-title">创建课程</h2>
      <form class="lw-form" aria-labelledby="course-create-title" method="post" novalidate @submit.prevent="submit">
        <div class="lw-form-row">
          <label class="lw-field lw-field--wide">
            <span class="lw-field-label">课程名称（必填）</span>
            <input v-model.trim="form.name" name="name" required class="text-input" placeholder="例如：操作系统原理" data-testid="course-name" />
            <span v-if="errors.name" class="lw-form-error" role="alert">{{ errors.name }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">学期</span>
            <input v-model.trim="form.term" class="text-input" placeholder="例如：2026-春" data-testid="course-term" />
          </label>
        </div>
        <div class="lw-form-row">
          <label v-if="organizations.length" class="lw-field lw-field--wide">
            <span class="lw-field-label">课程付款方式</span>
            <select v-model="form.organizationId" class="text-input" name="organizationId" data-testid="course-organization">
              <option value="">使用已有项目</option>
              <option v-for="org in organizations" :key="org.id" :value="org.id">在「{{ org.name }}」新建付款项目</option>
            </select>
          </label>
          <ProjectPicker v-if="!form.organizationId" v-model="form.billingProjectId" owner-only label="付款项目（需为所有者）" test-id="course-billing" />
          <p v-else class="lw-hint">平台会为本课创建付款项目。新建实验时仍需选择你的可写项目。</p>
        </div>
        <div class="lw-form-row">
          <label class="lw-field">
            <span class="lw-field-label">并发上限</span>
            <input v-model.trim="form.concurrencyCap" class="text-input" inputmode="numeric" placeholder="100" data-testid="course-concurrency" />
          </label>
          <label class="lw-field">
            <span class="lw-field-label">小组人数下限</span>
            <input v-model.trim="form.groupMin" class="text-input" inputmode="numeric" data-testid="course-group-min" />
          </label>
          <label class="lw-field">
            <span class="lw-field-label">小组人数上限</span>
            <input v-model.trim="form.groupMax" class="text-input" inputmode="numeric" data-testid="course-group-max" />
            <span v-if="errors.group" class="lw-form-error" role="alert">{{ errors.group }}</span>
          </label>
        </div>
        <DiagnosticBanner v-if="createDiagnostic" :diagnostic="createDiagnostic" :retryable="false" />
        <div class="lw-actions">
          <button type="submit" class="filled-button" :disabled="submitting" data-testid="course-submit">创建课程</button>
        </div>
      </form>
    </section>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { RouterLink, useRoute, useRouter } from 'vue-router'
import { experimentCreateCourse, experimentListCourses, experimentSetMember } from '@labweaver/client-sdk'
import type { Course } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import ProjectPicker from './components/ProjectPicker.vue'
import { useMe } from '@/composables/useAccount'
import { diagnosticFromError, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { idempotencyKey } from '@/utils/format'
import { useCollection } from './teaching'

interface CourseForm {
  name: string
  term: string
  organizationId: string
  concurrencyCap: string
  groupMin: string
  groupMax: string
  billingProjectId: string
}

const router = useRouter()
const { me, load: loadMe } = useMe()
const { state: courses, items, load } = useCollection(cursor => experimentListCourses({ query: { limit: 50, cursor } }), 'COURSE_LIST_FAILED', '课程')
const route = useRoute()
const invitation = ref('')
const inviteCode = ref('')
const joining = ref(false)
const joinDiagnostic = ref<DiagnosticViewModel | null>(null)
watch(() => route.query.join, id => {
  invitation.value = typeof id === 'string' ? `${location.origin}/experiments/courses?join=${encodeURIComponent(id)}` : ''
  inviteCode.value = ''
  joinDiagnostic.value = null
}, { immediate: true })
const termFilter = ref('')
const submitting = ref(false)
const createDiagnostic = ref<DiagnosticViewModel | null>(null)
const errors = ref<{ name?: string; group?: string }>({})
const form = ref<CourseForm>({ name: '', term: '', organizationId: '', concurrencyCap: '', groupMin: '', groupMax: '', billingProjectId: '' })

const isTeacher = computed(() => {
  if (me.value.kind !== 'success') return false
  const roles = me.value.data.roles
  return roles.includes('teacher') || roles.includes('platform_admin')
})
const organizations = computed(() => (me.value.kind === 'success' ? me.value.data.organizations.filter(org => org.member) : []))
const loading = computed(() => courses.value.kind === 'loading')

const columns: DataTableColumn[] = [
  { key: 'name', title: '课程' },
  { key: 'term', title: '学期' },
  { key: 'status', title: '状态' },
  { key: 'concurrencyCap', title: '并发上限' },
  { key: 'group', title: '小组人数' },
  { key: 'invite', title: '邀请码' },
]

function detailLink(course: Course) {
  return { path: `/experiments/courses/${course.id}` }
}
function open(course: Course) {
  void router.push(detailLink(course))
}
function groupText(course: Course): string {
  if (course.groupMin == null && course.groupMax == null) return '不限'
  return `${course.groupMin ?? '?'} – ${course.groupMax ?? '?'}`
}
function filtered(data: Course[]): Course[] {
  const term = termFilter.value.trim()
  if (!term) return data
  return data.filter((course) => (course.term ?? '').includes(term))
}

function invitationCourseId(value: string) {
  const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i
  if (uuid.test(value)) return value.toLowerCase()
  if (!URL.canParse(value, location.origin)) return null
  const url = new URL(value, location.origin)
  if (url.origin !== location.origin || url.username || url.password) return null
  const id = url.pathname === '/experiments/courses' ? url.searchParams.get('join') : url.pathname.match(/^\/experiments\/courses\/([^/]+)$/)?.[1]
  return id && uuid.test(id) ? id.toLowerCase() : null
}

async function joinCourse() {
  if (joining.value || me.value.kind !== 'success') return
  const id = invitationCourseId(invitation.value)
  joinDiagnostic.value = null
  if (!id || !inviteCode.value) {
    joinDiagnostic.value = makeDiagnostic('COURSE_INVITATION_INVALID', '请粘贴本站的课程邀请链接，并单独填写邀请码。')
    return
  }
  if (courses.value.kind === 'error') {
    joinDiagnostic.value = makeDiagnostic('COURSE_LIST_FAILED', '无法确认你是否已加入，请先刷新课程列表。')
    return
  }
  const existing = items.value.find(course => course.id === id)
  if (existing) {
    open(existing)
    return
  }
  const { issuer, subject } = me.value.data
  joining.value = true
  try {
    const result = await experimentSetMember({
      path: { id }, headers: { 'Idempotency-Key': idempotencyKey() },
      body: { issuer, subjectId: subject, role: 'student', inviteCode: inviteCode.value },
    })
    if (result.error) {
      const diagnostic = diagnosticFromError(result.error, 'COURSE_JOIN_FAILED', '加入课程失败。')
      if (diagnostic.status === 403 || diagnostic.status === 404) diagnostic.nextStep = '请向教师核对课程链接和最新邀请码，确认课程尚未归档、邀请仍已开启。'
      joinDiagnostic.value = diagnostic
      return
    }
    inviteCode.value = ''
    await router.push(`/experiments/courses/${id}`)
  } finally {
    joining.value = false
  }
}

function parseNonNegativeInt(value: string): number | null | undefined {
  const trimmed = value.trim()
  if (!trimmed) return null
  if (!/^\d+$/.test(trimmed)) return undefined
  return Number(trimmed)
}

async function submit() {
  createDiagnostic.value = null
  errors.value = {}
  if (!form.value.name.trim()) {
    errors.value = { name: '请填写课程名称。' }
    return
  }
  const groupMin = parseNonNegativeInt(form.value.groupMin)
  const groupMax = parseNonNegativeInt(form.value.groupMax)
  if (groupMin === undefined || groupMax === undefined || groupMin === 0 || groupMax === 0) {
    errors.value = { group: '小组人数上下限必须是正整数。' }
    return
  }
  if (groupMin != null && groupMax != null && groupMin > groupMax) {
    errors.value = { group: '小组人数下限不能大于上限。' }
    return
  }
  const concurrencyCap = parseNonNegativeInt(form.value.concurrencyCap)
  if (concurrencyCap === undefined || (concurrencyCap != null && concurrencyCap > 1000)) {
    createDiagnostic.value = makeDiagnostic('COURSE_FORM_INVALID', '并发上限必须是 0 至 1000 的整数。')
    return
  }
  if (!form.value.organizationId && !form.value.billingProjectId) {
    createDiagnostic.value = makeDiagnostic('COURSE_FORM_INVALID', '请选择付款项目，或选择所属组织来创建付款项目。')
    return
  }
  submitting.value = true
  try {
    const result = await experimentCreateCourse({
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: {
        name: form.value.name.trim(),
        term: form.value.term.trim() || null,
        organizationId: form.value.organizationId || null,
        concurrencyCap: concurrencyCap ?? null,
        groupMin: groupMin ?? null,
        groupMax: groupMax ?? null,
        billingProjectId: form.value.organizationId ? null : form.value.billingProjectId,
      },
    })
    if (result.error) {
      createDiagnostic.value = diagnosticFromError(result.error, 'COURSE_CREATE_FAILED', '创建课程失败；表单内容已保留。')
      return
    }
    await router.push(detailLink(result.data))
  } finally {
    submitting.value = false
  }
}

onMounted(() => {
  void loadMe()
  void load()
})
</script>

<style scoped>
.course-list-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-3);
  margin-bottom: var(--space-3);
}
.course-list-header h2 { font: var(--md-sys-title-medium); margin-right: auto; }
.course-term-filter { display: grid; gap: var(--space-1); }
.course-link { color: var(--md-sys-color-primary); }
</style>