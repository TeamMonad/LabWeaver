<template>
  <section class="md-card lw-card" aria-labelledby="capacity-title">
    <div class="lw-actions">
      <h2 id="capacity-title">课堂并发</h2>
      <button class="text-button small" type="button" :disabled="refreshing || busy" data-testid="capacity-refresh" @click="refresh">刷新用量和预留</button>
    </div>
    <AsyncStateView :state="pool" empty-text="未找到本课程的资源池，请联系管理员检查课程付款项目和资源池。" @retry="refresh">
      <template #success="{ data }">
        <div class="lw-actions" role="status" data-testid="course-capacity">
          <span>运行环境 <strong>{{ data.runningEnvironments ?? '—' }}</strong></span>
          <span>并发上限 <strong>{{ data.concurrencyCap ?? '—' }}</strong></span>
          <span>排队等待 <strong>{{ data.waiting ?? '—' }}</strong></span>
        </div>
        <p v-if="data.waiting" class="lw-hint">有环境在等待启动。请提醒学生停止闲置环境，名额释放后平台会自动继续。</p>
        <p v-if="data.running" class="lw-hint">运行资源：CPU {{ data.running.cpu ?? '—' }} · 内存 {{ data.running.memory ?? '—' }} · GPU {{ data.running.gpu ?? '—' }} · 虚拟机 {{ data.running.vmCount ?? '—' }}</p>
      </template>
    </AsyncStateView>
  </section>
  <template v-if="admin && editable && course.organizationId">
    <CourseLimitsPanel
      v-if="coursePool && pool.kind === 'success'"
      :key="`${coursePool.id}:${course.billingProjectId}:${course.concurrencyCap}`"
      :course="course"
      :pool-id="coursePool.id"
      @saved="loadPool"
    />
    <p v-else-if="pool.kind === 'empty'" class="lw-hint">缺少课程池，无法核对单学生上限。请先在<RouterLink to="/supervisor/pools">资源池</RouterLink>核对课程与组织的绑定。</p>
  </template>
  <section class="md-card lw-card" aria-labelledby="reservations-title">
    <div class="lw-actions">
      <h2 id="reservations-title">课堂预留</h2>
      <button v-if="editable" type="button" class="filled-button small" :disabled="busy || refreshing" data-testid="reservation-open" @click="start">{{ admin ? '登记预留' : '申请预留' }}</button>
    </div>
    <p class="lw-hint">批准后按每周时段生效。「当前时段」按预留时区计算，不代表环境已经启动。已取消的记录仅供查询。</p>
    <p v-if="editable" class="lw-hint">待审批申请可撤回。{{ admin ? '取消已批准或生效中的预留会停止后续每周占位，不会停止已有学生环境。' : '已批准或生效中的预留须由平台管理员取消。' }}</p>
    <p v-if="notice" role="status">{{ notice }}</p>
    <DiagnosticBanner v-if="actionError && !open" :diagnostic="actionError" :retryable="false" />
    <DiagnosticBanner v-if="templateState.kind === 'error'" :diagnostic="templateState.diagnostic" @retry="loadTemplates" />
    <AsyncStateView :state="reservations" empty-text="本课程还没有课堂预留。" @retry="refresh">
      <template #success="{ data }">
        <DataTable :columns="columns" :rows="data" aria-label="本课程课堂预留">
          <template #templateVersionId="{ row }">{{ names.get(row.templateVersionId) ?? shortId(row.templateVersionId) }}</template>
          <template #window="{ row }">{{ days(row.weekdayMask) }}<br />{{ row.startTime }} – {{ row.endTime }} · {{ row.timezone }}</template>
          <template #nodeGroup="{ row }">{{ row.nodeGroup || '不限' }}</template>
          <template #status="{ row }">{{ activeIds.has(row.id) ? '已批准 · 当前时段' : statuses[row.status] ?? row.status }}</template>
          <template #actions="{ row }">
            <div class="lw-actions">
              <button v-if="allowed(row, 'approve')" type="button" class="text-button small" :disabled="busy || refreshing" :aria-label="`批准预留：${reservationSummary(row)}`" :data-testid="`approve-${row.id}`" @click="ask(row, 'approve')">批准预留</button>
              <button v-if="allowed(row, 'withdraw')" type="button" class="text-button small" :disabled="busy || refreshing" :aria-label="`撤回申请：${reservationSummary(row)}`" :data-testid="`withdraw-${row.id}`" @click="ask(row, 'withdraw')">撤回申请</button>
              <button v-if="allowed(row, 'cancel')" type="button" class="text-button small" :disabled="busy || refreshing" :aria-label="`取消预留：${reservationSummary(row)}`" :data-testid="`cancel-${row.id}`" @click="ask(row, 'cancel')">取消预留</button>
            </div>
          </template>
        </DataTable>
      </template>
    </AsyncStateView>
  </section>
  <FormDialog v-if="editable" :open="open" :title="admin ? '登记课堂预留' : '申请课堂预留'" :busy="busy" @close="open = false">
    <form :id="id" class="lw-form" method="post" @submit.prevent="submit" @input="actionError = null">
      <label class="lw-field" :for="`${id}-template`">
        <span class="lw-field-label">工作区模板版本（必选）</span>
        <select :id="`${id}-template`" v-model="form.templateVersionId" required class="text-input" name="template" data-testid="reservation-template">
          <option value="" disabled>选择平台或本课程的模板</option>
          <option v-for="template in choices" :key="template.id" :value="template.id">{{ templateVersionLabel(template) }}</option>
        </select>
      </label>
      <DiagnosticBanner v-if="templateState.kind === 'error'" :diagnostic="templateState.diagnostic" @retry="loadTemplates" />
      <p v-else-if="!choices.length && templateState.kind !== 'loading'" class="lw-hint">没有可用模板，请联系平台管理员登记模板。</p>
      <fieldset class="days">
        <legend>每周重复（至少一天）</legend>
        <label v-for="(day, index) in weekdays" :key="day"><input v-model="form.days" type="checkbox" name="weekday" :value="index" :data-testid="`weekday-${index}`" />{{ day }}</label>
      </fieldset>
      <div class="lw-form-row">
        <label class="lw-field">开始时间<input v-model="form.startTime" class="text-input" type="time" name="start" required data-testid="reservation-start" /></label>
        <label class="lw-field">结束时间<input v-model="form.endTime" class="text-input" type="time" name="end" required data-testid="reservation-end" /></label>
      </div>
      <label class="lw-field">预留时区<select v-model="form.timezone" class="text-input" name="timezone"><option>Asia/Shanghai</option><option>UTC</option></select></label>
      <label class="lw-field">节点分组<select v-model="form.nodeGroup" class="text-input" name="group" data-testid="reservation-node-group">
        <option value="">不限节点组</option><option v-for="group in groups" :key="group.name" :value="group.name">{{ group.name }}</option>
      </select></label>
      <DiagnosticBanner v-if="groupError" :diagnostic="groupError" @retry="loadGroups" />
      <label class="lw-field">环境数量（1–1000）<input v-model.number="form.count" class="text-input" type="number" name="count" required min="1" max="1000" data-testid="reservation-count" /></label>
      <p class="lw-hint">{{ admin ? '管理员登记会直接批准预留。' : '提交后须等平台管理员批准。' }}</p>
      <DiagnosticBanner v-if="actionError" :diagnostic="actionError" :retryable="false" />
    </form>
    <template #actions>
      <button type="button" class="text-button" :disabled="busy" @click="open = false">取消</button>
      <button type="submit" :form="id" class="filled-button" :disabled="busy || !choices.length" data-testid="reservation-submit">{{ admin ? '登记并批准' : '提交申请' }}</button>
    </template>
  </FormDialog>
  <ConfirmDialog v-bind="confirmation" @cancel="dismiss" @confirm="confirm" />
</template>
<script setup lang="ts">
import { computed, onMounted, onScopeDispose, ref, shallowRef, useId } from 'vue'
import { fromDate, getDayOfWeek, parseTime, toTime } from '@internationalized/date'
import { RouterLink } from 'vue-router'
import type { Course, Pool } from '@labweaver/client-sdk'
import CourseLimitsPanel from './CourseLimitsPanel.vue'
import { createReservation, getPoolAllocation, listNodeGroups, listPools, listReservations, listTemplates, type CreateReservation, type NodeGroup, type PoolAllocation, type Reservation } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import { reservationDays as weekdays, reservationStatuses as statuses, reservationSummary, reservationWeekdays as days, useReservationActions } from '@/composables/useReservationActions'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { collectCursorPages } from '@/utils/cursorPagination'
import { idempotencyKey, shortId } from '@/utils/format'
import { templateVersionLabel } from '@/utils/workspace'
import { useCollection } from '../teaching'
const props = defineProps<{ course: Course; manage: boolean; admin: boolean }>()
const emit = defineEmits<{ denied: [diagnostic: DiagnosticViewModel] }>()
const id = useId()
const denied = ref(false)
const editable = computed(() => props.manage && !props.course.archivedAt && !denied.value)
const columns = computed(() => [
  { key: 'templateVersionId', title: '模板' }, { key: 'window', title: '预留时段' }, { key: 'nodeGroup', title: '节点组' }, { key: 'count', title: '数量' }, { key: 'status', title: '状态' },
  ...(editable.value ? [{ key: 'actions', title: '操作' }] : []),
])
const pool = shallowRef<AsyncState<PoolAllocation>>({ kind: 'loading' })
const reservations = shallowRef<AsyncState<Reservation[]>>({ kind: 'loading' })
const { state: templateState, items: templates, load: loadTemplates } = useCollection(cursor => listTemplates({ query: { limit: 200, cursor } }), 'TEMPLATE_LIST_FAILED', '模板')
const choices = computed(() => templates.value.filter(t => t.visibility === 'platform' || (t.visibility === 'course' && t.ownerId === props.course.id)))
const names = computed(() => new Map(choices.value.map(t => [t.id, templateVersionLabel(t)])))
const groups = shallowRef<NodeGroup[]>([])
const groupError = ref<DiagnosticViewModel | null>(null)
const { allowed, ask, dismiss, confirm, confirmation, busy, actionError, notice } = useReservationActions({
  reservations,
  role: row => editable.value && row.courseId === props.course.id ? (props.admin ? 'admin' : 'teacher') : null,
  identify: row => names.value.get(row.templateVersionId) ?? shortId(row.templateVersionId),
  refresh: loadReservations,
  denied: handleDenied,
})
const open = ref(false)
const refreshing = ref(false)
const now = shallowRef(new Date())
const polling = ref(!props.course.archivedAt)
const coursePool = shallowRef<Pool>()
let disposed = false
onScopeDispose(() => { disposed = true; polling.value = false })
useVisiblePolling(refresh, polling, 15000, 30000)
const activeIds = computed(() => {
  const active = new Set<string>()
  if (props.course.archivedAt || reservations.value.kind !== 'success') return active
  for (const row of reservations.value.data) {
    if (row.status !== 'approved' || !['Asia/Shanghai', 'UTC'].includes(row.timezone)) continue
    const local = fromDate(now.value, row.timezone)
    const time = toTime(local)
    if ((row.weekdayMask & (1 << getDayOfWeek(local, 'zh-CN', 'mon'))) && time.compare(parseTime(row.startTime)) >= 0 && time.compare(parseTime(row.endTime)) < 0) active.add(row.id)
  }
  return active
})
function handleDenied(diagnostic: DiagnosticViewModel) {
  if (disposed || denied.value) return
  denied.value = true
  polling.value = false
  emit('denied', diagnostic)
}
function failure(error: unknown, code: string, message: string) {
  const diagnostic = diagnosticFromError(error, code, message)
  if (diagnostic.status === 403 || diagnostic.status === 404) handleDenied(diagnostic)
  return diagnostic
}
async function loadPool() {
  try {
    if (!coursePool.value) {
      const page = await collectCursorPages(cursor => listPools({ query: { limit: 200, cursor } }))
      if (disposed) return
      coursePool.value = page.items.find(p => p.kind === 'course' && p.ownerId === props.course.id)
    }
    if (!coursePool.value) { pool.value = { kind: 'empty' }; return }
    const result = await getPoolAllocation({ path: { id: coursePool.value.id } })
    if (result.error) throw result.error
    pool.value = { kind: 'success', data: result.data }
  } catch (error) {
    coursePool.value = undefined
    pool.value = { kind: 'error', diagnostic: failure(error, 'COURSE_POOL_FAILED', '无法读取本课程的并发占用。') }
  }
}
async function loadReservations() {
  try {
    const page = await collectCursorPages(cursor => listReservations({ query: { limit: 200, cursor } }))
    if (disposed) return
    const rows = page.items.filter(r => r.courseId === props.course.id)
    reservations.value = rows.length ? { kind: 'success', data: rows } : { kind: 'empty' }
  } catch (error) {
    reservations.value = { kind: 'error', diagnostic: failure(error, 'COURSE_RESERVATIONS_FAILED', '无法读取课堂预留。') }
  }
}
async function refresh() {
  if (refreshing.value || disposed || busy.value || confirmation.value.open || open.value) return
  refreshing.value = true
  now.value = new Date()
  await Promise.all([loadPool(), loadReservations()])
  polling.value = !disposed && !denied.value && !props.course.archivedAt && pool.value.kind !== 'error' && reservations.value.kind !== 'error'
  refreshing.value = false
}
async function loadGroups() {
  const result = await listNodeGroups()
  groupError.value = result.error ? diagnosticFromError(result.error, 'NODE_GROUPS_FAILED', '无法读取节点组，可选择不限节点组。') : null
  groups.value = result.data?.items ?? []
}
function initial() {
  return { templateVersionId: '', days: [] as number[], startTime: '', endTime: '', timezone: 'Asia/Shanghai', nodeGroup: '', count: 1 }
}
const form = ref(initial())
function start() {
  form.value = initial()
  actionError.value = null
  open.value = true
  void loadGroups()
}
function submit() {
  const { days, ...fields } = form.value
  if (!days.length || fields.startTime >= fields.endTime) {
    actionError.value = makeDiagnostic('RESERVATION_DATES', '请至少选择一天，结束时间须晚于开始时间，不可跨午夜。')
    return
  }
  void save({ courseId: props.course.id, ...fields, weekdayMask: days.reduce((mask, day) => mask | (1 << day), 0) })
}
async function save(body: CreateReservation) {
  if (!editable.value || busy.value) return
  busy.value = true
  actionError.value = null
  notice.value = ''
  try {
    const result = await createReservation({ headers: { 'Idempotency-Key': idempotencyKey() }, body })
    if (disposed) return
    if (result.error) {
      const diagnostic = failure(result.error, 'COURSE_RESERVATION_FAILED', '预留未能提交，请核对时段后重试。')
      if (diagnostic.status === 409) {
        diagnostic.nextStep = '请关闭登记窗口，核对已有记录。重复登记不会批准待审批申请，请平台管理员在原记录上操作。'
        await loadReservations()
      }
      actionError.value = diagnostic
      return
    }
    open.value = false
    notice.value = `课堂预留：${statuses[result.data.status] ?? result.data.status}。`
    await loadReservations()
  } finally { busy.value = false }
}
onMounted(() => { void refresh(); void loadTemplates() })
</script>
<style scoped>
h2 { margin-inline-end: auto; }
.lw-form, .lw-field { min-inline-size: 0; grid-template-columns: minmax(0, 1fr); }
.lw-form-row .lw-field { flex: 1 1 12rem; }
.days { display: flex; flex-wrap: wrap; gap: var(--space-2); border: 1px solid var(--md-sys-color-outline-variant); padding: var(--space-2); border-radius: var(--md-sys-shape-medium); }
.days label { display: inline-flex; align-items: center; gap: var(--space-1); min-block-size: 44px; cursor: pointer; }
.days input { inline-size: 1.1em; block-size: 1.1em; accent-color: var(--md-sys-color-primary); }
</style>
