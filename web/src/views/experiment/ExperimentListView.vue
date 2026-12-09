<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>实验</h1>
      <p>课程下的实验。教师发布 Release、创建与重置作业、登记延期；学生进入实验提交并查看评测与成绩。</p>
    </header>

    <DiagnosticBanner v-if="createDiagnostic" :diagnostic="createDiagnostic" />

    <section v-if="isTeacher" class="md-card lw-card" aria-labelledby="experiment-create-title">
      <h2 id="experiment-create-title">新建实验</h2>
      <form class="lw-form" novalidate @submit.prevent="submit">
        <div class="lw-form-row">
          <label class="lw-field lw-field--wide">
            <span class="lw-field-label">实验标题</span>
            <input v-model.trim="form.title" class="text-input" placeholder="例如：xv6 系统调用" data-testid="experiment-title" />
            <span v-if="errors.title" class="lw-form-error">{{ errors.title }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">所属课程 ID（可选）</span>
            <input v-model.trim="form.courseId" class="text-input lw-mono" data-testid="experiment-course" />
          </label>
          <label class="lw-field">
            <span class="lw-field-label">项目 ID</span>
            <input v-model.trim="form.projectId" class="text-input lw-mono" placeholder="实验环境与付款项目" data-testid="experiment-project" />
            <span v-if="errors.projectId" class="lw-form-error">{{ errors.projectId }}</span>
          </label>
        </div>
        <div class="lw-actions">
          <button type="submit" class="filled-button" :disabled="submitting" data-testid="experiment-submit">创建实验</button>
        </div>
      </form>
    </section>

    <section class="md-card lw-card" aria-labelledby="experiment-list-title">
      <div class="experiment-list-header">
        <h2 id="experiment-list-title">实验列表</h2>
        <p v-if="courseFilter" class="lw-hint" data-testid="experiment-course-filter">已按课程 <code class="lw-mono">{{ shortId(courseFilter) }}</code> 筛选。</p>
        <button type="button" class="text-button small" :disabled="loading" @click="load">刷新</button>
      </div>
      <AsyncStateView :state="experiments" empty-text="还没有实验。" @retry="load">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="filtered(data)" aria-label="实验列表" interactive @row-click="open">
            <template #title="{ row }">
              <RouterLink :to="detailLink(row)" class="experiment-link">{{ row.title }}</RouterLink>
            </template>
            <template #courseId="{ row }"><code class="lw-mono">{{ row.courseId ? shortId(row.courseId) : '—' }}</code></template>
            <template #projectId="{ row }"><code class="lw-mono">{{ shortId(row.projectId) }}</code></template>
            <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { RouterLink, useRoute, useRouter } from 'vue-router'
import { experimentCreate, experimentList } from '@labweaver/client-sdk'
import type { Experiment } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { useMe } from '@/composables/useAccount'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { readCursorPage } from '@/utils/cursorPagination'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'

const route = useRoute()
const router = useRouter()
const { me, load: loadMe } = useMe()
const experiments = ref<AsyncState<Experiment[]>>({ kind: 'idle' })
const submitting = ref(false)
const createDiagnostic = ref<DiagnosticViewModel | null>(null)
const errors = ref<{ title?: string; projectId?: string }>({})
const form = ref({ title: '', courseId: '', projectId: '' })
let seen = new Set<string>()

const courseFilter = computed(() => (typeof route.query.courseId === 'string' ? route.query.courseId : null))
const isTeacher = computed(() => {
  if (me.value.kind !== 'success') return false
  const roles = me.value.data.roles
  return roles.includes('teacher') || roles.includes('platform_admin')
})
const loading = computed(() => experiments.value.kind === 'loading')

const columns: DataTableColumn[] = [
  { key: 'title', title: '实验' },
  { key: 'courseId', title: '课程' },
  { key: 'projectId', title: '项目' },
  { key: 'createdAt', title: '创建时间' },
]

function detailLink(experiment: Experiment) {
  return { path: `/experiments/experiments/${experiment.id}` }
}
function open(experiment: Experiment) {
  void router.push(detailLink(experiment))
}
function filtered(data: Experiment[]): Experiment[] {
  const course = courseFilter.value
  if (!course) return data
  return data.filter((experiment) => experiment.courseId === course)
}

async function load() {
  experiments.value = { kind: 'loading', message: '加载实验…' }
  seen = new Set<string>()
  try {
    const result = await readCursorPage((cursor) => experimentList({ query: { limit: 50, ...(cursor ? { cursor } : {}) } }), undefined, seen)
    experiments.value = result.items.length > 0 ? { kind: 'success', data: result.items } : { kind: 'empty' }
  } catch (error) {
    experiments.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'EXPERIMENT_LIST_FAILED', '加载实验失败。') }
  }
}

async function submit() {
  createDiagnostic.value = null
  errors.value = {}
  if (!form.value.title.trim()) {
    errors.value = { title: '请填写实验标题。' }
    return
  }
  if (!form.value.projectId.trim()) {
    errors.value = { projectId: '请填写项目 ID。' }
    return
  }
  submitting.value = true
  try {
    const result = await experimentCreate({
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: {
        title: form.value.title.trim(),
        projectId: form.value.projectId.trim(),
        courseId: form.value.courseId.trim() || null,
      },
    })
    if (result.error) {
      createDiagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_CREATE_FAILED', '创建实验失败；表单内容已保留。')
      return
    }
    form.value = { title: '', courseId: '', projectId: '' }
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
.experiment-list-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-3);
  margin-bottom: var(--space-3);
}
.experiment-list-header h2 { font: var(--md-sys-title-medium); }
.experiment-list-header .lw-hint { margin-right: auto; }
.experiment-link { color: var(--md-sys-color-primary); }
</style>