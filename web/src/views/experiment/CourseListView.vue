<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>我的课程</h1>
      <p>你加入或任教的课程。学生视角只读并进入实验与提交；教师可以创建课程、管理成员与成绩。</p>
    </header>

    <DiagnosticBanner v-if="createDiagnostic" :diagnostic="createDiagnostic" />

    <section v-if="isTeacher" class="md-card lw-card" aria-labelledby="course-create-title">
      <h2 id="course-create-title">创建课程</h2>
      <form class="lw-form" novalidate @submit.prevent="submit">
        <div class="lw-form-row">
          <label class="lw-field lw-field--wide">
            <span class="lw-field-label">课程名称</span>
            <input v-model.trim="form.name" class="text-input" placeholder="例如：操作系统原理" data-testid="course-name" />
            <span v-if="errors.name" class="lw-form-error">{{ errors.name }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">学期</span>
            <input v-model.trim="form.term" class="text-input" placeholder="例如：2026-春" data-testid="course-term" />
          </label>
          <label class="lw-field">
            <span class="lw-field-label">所属组织</span>
            <AppSelect v-model="form.organizationId" data-testid="course-organization" placeholder="不指定组织">
              <option value="">不指定组织</option>
              <option v-for="org in organizations" :key="org.id" :value="org.id">{{ org.name }}</option>
            </AppSelect>
            <span class="lw-hint">选择组织后平台会在该组织内创建课程付款项目。</span>
          </label>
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
            <span v-if="errors.group" class="lw-form-error">{{ errors.group }}</span>
          </label>
          <label class="lw-field lw-field--wide">
            <span class="lw-field-label">付款项目 ID（可选）</span>
            <input v-model.trim="form.billingProjectId" class="text-input lw-mono" placeholder="未选组织时填写" data-testid="course-billing" />
          </label>
        </div>
        <div class="lw-actions">
          <button type="submit" class="filled-button" :disabled="submitting" data-testid="course-submit">创建课程</button>
        </div>
      </form>
    </section>

    <section class="md-card lw-card" aria-labelledby="course-list-title">
      <div class="course-list-header">
        <h2 id="course-list-title">课程列表</h2>
        <label class="course-term-filter">
          <span class="lw-field-label">按学期筛选</span>
          <input v-model.trim="termFilter" class="text-input" placeholder="全部学期" data-testid="course-term-filter" />
        </label>
        <button type="button" class="text-button small" :disabled="loading" @click="load">刷新</button>
      </div>
      <AsyncStateView :state="courses" empty-text="还没有课程。" @retry="load">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="filtered(data)" aria-label="课程列表" interactive @row-click="open">
            <template #name="{ row }">
              <RouterLink :to="detailLink(row)" class="course-link">{{ row.name }}</RouterLink>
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
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { RouterLink, useRouter } from 'vue-router'
import { experimentCreateCourse, experimentListCourses } from '@labweaver/client-sdk'
import type { Course } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { useMe } from '@/composables/useAccount'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { idempotencyKey } from '@/utils/format'
import { readCursorPage } from '@/utils/cursorPagination'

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
const courses = ref<AsyncState<Course[]>>({ kind: 'idle' })
const termFilter = ref('')
const submitting = ref(false)
const createDiagnostic = ref<DiagnosticViewModel | null>(null)
const errors = ref<{ name?: string; group?: string }>({})
const form = ref<CourseForm>({ name: '', term: '', organizationId: '', concurrencyCap: '', groupMin: '', groupMax: '', billingProjectId: '' })
let seen = new Set<string>()

const isTeacher = computed(() => {
  if (me.value.kind !== 'success') return false
  const roles = me.value.data.roles
  return roles.includes('teacher') || roles.includes('platform_admin')
})
const organizations = computed(() => (me.value.kind === 'success' ? me.value.data.organizations : []))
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

async function load() {
  courses.value = { kind: 'loading', message: '加载课程…' }
  seen = new Set<string>()
  try {
    const result = await readCursorPage((cursor) => experimentListCourses({ query: { limit: 50, ...(cursor ? { cursor } : {}) } }), undefined, seen)
    courses.value = result.items.length > 0 ? { kind: 'success', data: result.items } : { kind: 'empty' }
  } catch (error) {
    courses.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'COURSE_LIST_FAILED', '加载课程失败。') }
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
  if (groupMin === undefined || groupMax === undefined) {
    errors.value = { group: '小组人数上下限必须是非负整数。' }
    return
  }
  if (groupMin != null && groupMax != null && groupMin > groupMax) {
    errors.value = { group: '小组人数下限不能大于上限。' }
    return
  }
  const concurrencyCap = parseNonNegativeInt(form.value.concurrencyCap)
  if (concurrencyCap === undefined) {
    createDiagnostic.value = makeDiagnostic('COURSE_FORM_INVALID', '并发上限必须是非负整数。', false)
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
        billingProjectId: form.value.billingProjectId.trim() || null,
      },
    })
    if (result.error) {
      createDiagnostic.value = diagnosticFromError(result.error, 'COURSE_CREATE_FAILED', '创建课程失败；表单内容已保留。')
      return
    }
    form.value = { name: '', term: '', organizationId: '', concurrencyCap: '', groupMin: '', groupMax: '', billingProjectId: '' }
    await load()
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