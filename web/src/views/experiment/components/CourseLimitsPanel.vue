<template>
  <section class="md-card lw-card course-limits" aria-labelledby="course-limits-title" data-testid="course-limits">
    <div class="lw-actions">
      <h2 id="course-limits-title">单学生上限与课程池余量</h2>
      <button type="button" class="text-button small" :disabled="state.kind === 'loading' || editing" data-testid="course-limits-refresh" @click="load">刷新额度</button>
      <RouterLink :to="{ path: '/supervisor/pools', query: { poolId } }" data-testid="course-pool-link">查看课程池和上级池</RouterLink>
    </div>
    <p v-if="notice" role="status">{{ notice }}</p>
    <AsyncStateView :state="state" @retry="load">
      <template #success="{ data }">
        <div class="lw-actions" data-testid="course-limit-summary">
          <GcpStatusPill :state="data.approved ? 'ready' : 'unknown'" :label="data.approved ? `单学生上限已批准 · 版本 ${data.revision}` : '单学生上限未批准'" />
          <span>已预留个人项目 <strong>{{ data.reserved }} / {{ data.individual }}</strong></span>
          <span>尚缺个人项目 <strong>{{ data.missing }} 人</strong></span>
        </div>
        <p v-if="!data.approved" class="lw-hint">当前仅有默认参考值。自动创建付款项目、临时提额或登记课堂时段都不会批准单学生上限。</p>
        <p v-if="data.overcommitted" class="warning" role="alert">课程池或上级池已超配，当前不能新增预留。请逐级核对课程池、组织池和平台根池；提高单学生上限不能绕过上级池。</p>
        <DataTable :columns="columns" :rows="data.rows" aria-label="单学生上限与课程池资源对照">
          <template #required="{ row }">
            <span :class="{ warning: row.short }">{{ row.required }}{{ row.short ? '（余量不足）' : '' }}</span>
          </template>
        </DataTable>
        <p class="lw-hint">{{ data.approved ? '单项目基准为当前批准值。' : '未批准前不推算待预留量。' }}待预留估算按未预留个人项目的实际上限，加上尚缺个人项目人数乘以单项目基准；空班按首位学生计。小组已占用的额度已从余量中扣除。</p>
        <p class="lw-hint">按执行项目预留整份上限，同一项目多台机器不重复计算。停止机器不释放这份预留。课堂并发限制同时运行的环境数，不是可预留项目数。</p>
        <p>保存隐藏付款项目的配额会同时批准符合条件的学生项目上限，不会为全班预占资源。学生项目已有专属上限时优先使用专属值，不继承付款项目的 GPU 或特权容器能力。</p>
        <p class="lw-hint">这里是一次性核对，不是开课许可。请另核对模板和已有资源的实际内存、虚拟机运行开销、磁盘与共享卷，以及各级资源池余量、并发限制和付款账户。</p>
        <button v-if="!editing" type="button" class="outlined-button" data-testid="course-limits-edit" @click="startEdit">{{ data.approved ? '调整单学生上限' : '核对并批准单学生上限' }}</button>
        <template v-else>
          <h3>课程专用隐藏付款项目 · {{ course.name }}</h3>
          <ProjectLimitsPanel
            :project-id="course.billingProjectId"
            :course-name="course.name"
            @saving="saving = $event"
            @saved="onSaved"
          />
          <button type="button" class="text-button small" :disabled="saving" @click="editing = false">关闭编辑，放弃未保存的修改</button>
        </template>
      </template>
    </AsyncStateView>
  </section>
</template>
<script setup lang="ts">
import { onMounted, onScopeDispose, ref, shallowRef } from 'vue'
import { RouterLink } from 'vue-router'
import { getAdminCourseLimits } from '@labweaver/client-sdk'
import type { Course, CourseLimits, ProjectLimits } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable from '@/components/common/DataTable.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import ProjectLimitsPanel from '@/components/supervisor/ProjectLimitsPanel.vue'
import { diagnosticFromError, makeDiagnostic, type AsyncState } from '@/types/async'
import { formatBytes } from '@/utils/format'
import { parseQuantity } from '@/utils/quantity'

const props = defineProps<{ course: Course; poolId: string }>()
const emit = defineEmits<{ saved: [] }>()
const editing = ref(false)
const saving = ref(false)
const notice = ref('')
const state = shallowRef<AsyncState<ReturnType<typeof summary>>>({ kind: 'idle' })
const columns = [
  { key: 'label', title: '资源' }, { key: 'limit', title: '单项目基准' },
  { key: 'available', title: '课程池当前可用' }, { key: 'required', title: '待预留估算' },
]
let disposed = false
onScopeDispose(() => { disposed = true })

// Work in integer millicores and bytes. Never retain individual project IDs in the view model.
function milli(value: string | null | undefined) {
  const cores = parseQuantity(value)
  return cores == null ? null : Math.round(cores * 1000)
}
function summary(snapshot: CourseLimits) {
  const { approved, overcommitted, available, limits, students, missingIndividualProjects: missing } = snapshot
  const needed = { cpu: 0, memory: 0, storage: 0, vm: 0, gpu: 0 }
  function add(item: ProjectLimits, count: number) {
    needed.cpu += milli(item.cpu)! * count
    needed.memory += parseQuantity(item.memory)! * count
    needed.storage += item.storageGiB * count
    needed.vm += item.vmCount * count
    needed.gpu += item.gpu * count
  }
  if (approved) add(limits, students.length ? missing : Math.max(1, missing))
  let reserved = 0
  for (const student of students) {
    if (student.reserved) reserved++
    else if (approved) add(student.limits, 1)
  }
  function row(label: string, limit: string, free: number | null | undefined, demand: number, format: (amount: number) => string = String) {
    return {
      label, limit,
      available: overcommitted ? '超配，需核对' : free == null ? '未提供' : format(free),
      required: approved ? format(demand) : '—',
      short: approved && !overcommitted && free != null && demand > free,
    }
  }
  return {
    approved, overcommitted, revision: limits.revision, missing, reserved, individual: students.length,
    rows: [
      row('CPU', limits.cpu, milli(available.cpu), needed.cpu, value => `${value / 1000} 核`),
      row('内存', limits.memory, parseQuantity(available.memory), needed.memory, formatBytes),
      row('存储（GiB）', String(limits.storageGiB), available.storageGib, needed.storage),
      row('虚拟机（台）', String(limits.vmCount), available.vmCount, needed.vm),
      row('GPU（块）', approved ? '不继承' : '—', available.gpu == null ? null : Number(available.gpu), needed.gpu),
    ],
  }
}
async function load() {
  if (editing.value || state.value.kind === 'loading') return
  state.value = { kind: 'loading', message: '正在核对课程付款项目和各级资源池…' }
  try {
    const { course, poolId } = props
    const result = await getAdminCourseLimits({ path: { courseId: course.id } })
    if (disposed) return
    if (result.error) throw result.error
    const data = result.data
    if (data.courseId !== course.id || data.coursePoolId !== poolId || data.payerProjectId !== course.billingProjectId
      || data.limits.projectId !== course.billingProjectId || data.concurrencyCap !== course.concurrencyCap) {
      state.value = { kind: 'error', diagnostic: makeDiagnostic('COURSE_LIMITS_CHANGED', '课程、付款项目、并发上限或课程池已变化。请刷新课程后重新核对。') }
      return
    }
    state.value = { kind: 'success', data: summary(data) }
  } catch (error) {
    const diagnostic = diagnosticFromError(error, 'COURSE_LIMITS_FAILED', '无法核对单学生上限，暂不能审批。')
    if (diagnostic.status === 404) diagnostic.nextStep = '请确认课程未归档，具有同组织的专用隐藏付款项目，且课程池绑定了该项目并隶属对应组织池。'
    if (diagnostic.status === 403) diagnostic.nextStep = '只有平台管理员可核对和批准单学生上限。请刷新课程确认权限。'
    state.value = { kind: 'error', diagnostic }
  }
}
function startEdit() {
  notice.value = ''
  editing.value = true
}
function onSaved() {
  editing.value = false
  notice.value = '付款项目配额已保存。请核对最新审批状态和课程池余量。'
  emit('saved')
  void load()
}
onMounted(load)
</script>
<style scoped>
.course-limits { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--space-3); overflow-wrap: anywhere; }
h2 { margin-inline-end: auto; }
.warning { color: var(--md-sys-color-error); }
.course-limits :deep(.async-state-view) { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--space-3); }
.course-limits :deep(.async-state-view > button) { justify-self: start; }
</style>
