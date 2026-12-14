<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>{{ courseFilter ? `${courseName(courseFilter)} · 实验` : '实验' }}</h1>
      <p>打开实验，查看已发布的版本、开始作业或查询成绩。</p>
    </header>
    <DiagnosticBanner v-if="me.kind === 'error'" :diagnostic="me.diagnostic" @retry="loadMe()" />
    <DiagnosticBanner v-if="courses.kind === 'error'" :diagnostic="courses.diagnostic" @retry="loadCourses" />
    <DiagnosticBanner v-if="roleState.kind === 'error'" :diagnostic="roleState.diagnostic" @retry="loadRole" />
    <section v-if="canCreate" class="md-card lw-card" aria-labelledby="experiment-create-title">
      <h2 id="experiment-create-title">新建实验</h2>
      <form class="lw-form" aria-labelledby="experiment-create-title" method="post" @submit.prevent="submit">
        <div class="lw-form-row">
          <label class="lw-field lw-field--wide" for="experiment-title">
            <span class="lw-field-label">实验标题（必填）</span>
            <input id="experiment-title" v-model.trim="title" required name="title" class="text-input" placeholder="例如：两数之和" data-testid="experiment-title" />
          </label>
          <label class="lw-field lw-field--wide" for="experiment-course">
            <span class="lw-field-label">所属课程</span>
            <select id="experiment-course" v-model="courseId" :disabled="!!courseFilter" class="text-input" name="courseId" data-testid="experiment-course">
              <option value="">独立实验（不属于课程）</option>
              <option v-for="course in activeCourses" :key="course.id" :value="course.id">{{ course.name }} {{ course.term }}</option>
            </select>
          </label>
          <ProjectPicker v-model="projectId" label="实验项目（必填）" test-id="experiment-project" />
        </div>
        <p class="lw-hint">选择你已有的可写项目。课程付款项目不等于实验项目；独立实验发布时需要项目所有者权限。</p>
        <DiagnosticBanner v-if="createDiagnostic" :diagnostic="createDiagnostic" :retryable="false" />
        <div class="lw-actions">
          <button type="submit" class="filled-button" :disabled="submitting" data-testid="experiment-submit">创建实验</button>
        </div>
      </form>
    </section>
    <section class="md-card lw-card" aria-labelledby="experiment-list-title">
      <div class="lw-actions">
        <h2 id="experiment-list-title">实验列表</h2>
        <RouterLink v-if="courseFilter" to="/experiments/experiments" data-testid="experiment-course-filter">查看全部实验</RouterLink>
        <button type="button" class="text-button small" :disabled="experiments.kind === 'loading'" @click="load">刷新</button>
      </div>
      <AsyncStateView :state="experiments" empty-text="还没有实验。" @retry="load">
        <template #success>
          <DataTable :columns="columns" :rows="filtered" aria-label="实验列表" empty-text="本课程还没有实验。" interactive @row-click="open">
            <template #title="{ row }"><RouterLink :to="detailLink(row)" @click.stop>{{ row.title }}</RouterLink></template>
            <template #courseId="{ row }">{{ courseName(row.courseId) }}</template>
            <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { RouterLink, useRoute, useRouter } from 'vue-router'
import { experimentCreate, experimentList, experimentListCourses, type Experiment } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { useMe } from '@/composables/useAccount'
import { diagnosticFromError, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { formatTimestamp, idempotencyKey } from '@/utils/format'
import ProjectPicker from './components/ProjectPicker.vue'
import { useCollection } from './teaching'
import { useCourseRole } from './useCourseRole'

const route = useRoute()
const router = useRouter()
const { me, load: loadMe } = useMe()
const { state: experiments, items, load } = useCollection(cursor => experimentList({ query: { limit: 50, cursor } }), 'EXPERIMENT_LIST_FAILED', '实验')
const { state: courses, items: courseList, load: loadCourses } = useCollection(cursor => experimentListCourses({ query: { limit: 100, cursor } }), 'COURSE_LIST_FAILED', '课程')
const courseFilter = computed(() => typeof route.query.courseId === 'string' ? route.query.courseId : '')
const activeCourses = computed(() => courseList.value.filter(course => !course.archivedAt))
const filtered = computed(() => courseFilter.value ? items.value.filter(item => item.courseId === courseFilter.value) : items.value)
const title = ref('')
const projectId = ref('')
const courseId = ref('')
const submitting = ref(false)
const createDiagnostic = ref<DiagnosticViewModel | null>(null)
const { roleState, isTeacher, load: loadRole, onScopeChanged } = useCourseRole(() => courseId.value || null)
const platformTeacher = computed(() => me.value.kind === 'success' && me.value.data.roles.some(r => r === 'teacher' || r === 'platform_admin'))
const canCreate = computed(() => courseFilter.value ? isTeacher.value && activeCourses.value.some(c => c.id === courseFilter.value) : platformTeacher.value)
const columns = [{ key: 'title', title: '实验' }, { key: 'courseId', title: '课程' }, { key: 'createdAt', title: '创建时间' }]

function courseName(id?: string | null) {
  return id ? courseList.value.find(c => c.id === id)?.name ?? '课程' : '独立实验'
}
function detailLink(experiment: Experiment) {
  return { path: `/experiments/experiments/${experiment.id}` }
}
function open(experiment: Experiment) {
  void router.push(detailLink(experiment))
}
async function submit() {
  if (submitting.value) return
  createDiagnostic.value = null
  if (!title.value || !projectId.value) {
    createDiagnostic.value = makeDiagnostic('EXPERIMENT_FORM_INVALID', '请填写实验标题并选择可写项目。')
    return
  }
  if (courseId.value && !isTeacher.value) {
    createDiagnostic.value = makeDiagnostic('COURSE_TEACHER_REQUIRED', '只有本课程的教师可以创建实验。请选择任教的课程。')
    return
  }
  submitting.value = true
  try {
    const result = await experimentCreate({
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { title: title.value, projectId: projectId.value, courseId: courseId.value || null },
    })
    if (result.error) {
      createDiagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_CREATE_FAILED', '创建实验失败；表单内容已保留。')
      return
    }
    open(result.data)
  } finally {
    submitting.value = false
  }
}
onScopeChanged(() => { void loadCourses(); void load() })
watch(courseFilter, id => {
  title.value = projectId.value = ''
  createDiagnostic.value = null
  courseId.value = id
}, { immediate: true })
watch(courseId, () => { void loadRole() }, { immediate: true })
onMounted(() => { void loadCourses(); void load() })
</script>

<style scoped>
.lw-actions h2 { margin-inline-end: auto; }
.lw-field { min-inline-size: min(100%, 14rem); }
</style>
