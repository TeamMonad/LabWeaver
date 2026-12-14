<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>课堂预留</h1>
      <p>预留按每周时段重复。管理员新登记的预留直接批准，教师提交的申请请在下方「全部预留」逐条审批。预留只安排占位，不会启动学生环境。</p>
    </header>

    <DiagnosticBanner v-if="catalogError" :diagnostic="catalogError" :retryable="true" @retry="load" />
    <section v-if="admin" class="md-card lw-card" aria-labelledby="reservation-create-title">
      <h2 id="reservation-create-title">新建预留</h2>
      <form ref="registration" class="lw-form" aria-labelledby="reservation-create-title" method="post" novalidate @submit.prevent="submit">
        <div class="lw-form-row">
          <label class="lw-field lw-field--wide">
            <span class="lw-field-label">课程</span>
            <AppSelect v-model="form.courseId" id="reservation-course" required name="course" aria-label="课程" :aria-describedby="errors.courseId ? 'reservation-course-error' : undefined" :disabled="loading || busy" data-testid="reservation-course" @change="form.templateVersionId = ''; errors.courseId = undefined; errors.templateVersionId = undefined">
              <option value="" disabled>选择未归档课程</option>
              <option v-for="course in openCourses" :key="course.id" :value="course.id">{{ courseLabel(course.id) }}</option>
            </AppSelect>
            <span v-if="errors.courseId" id="reservation-course-error" class="lw-form-error">{{ errors.courseId }}</span>
          </label>
          <label class="lw-field lw-field--wide">
            <span class="lw-field-label">模板版本</span>
            <AppSelect v-model="form.templateVersionId" id="reservation-template" required name="template" aria-label="模板版本" :aria-describedby="errors.templateVersionId ? 'reservation-template-error' : undefined" :disabled="!form.courseId || loading || busy" data-testid="reservation-template" @change="errors.templateVersionId = undefined">
              <option value="" disabled>选择平台或本课程模板</option>
              <option v-for="template in choices" :key="template.id" :value="template.id">{{ templateVersionLabel(template) }} · {{ template.visibility === 'course' ? '课程' : '平台' }}</option>
            </AppSelect>
            <span v-if="errors.templateVersionId" id="reservation-template-error" class="lw-form-error">{{ errors.templateVersionId }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">节点分组</span>
            <AppSelect v-model="form.nodeGroup" name="nodeGroup" aria-label="节点分组" :disabled="loading || busy" data-testid="reservation-node-group">
              <option value="">不限节点组</option>
              <option v-for="group in groups" :key="group.name" :value="group.name">{{ group.name }}</option>
            </AppSelect>
            <span v-if="errors.nodeGroup" class="lw-form-error">{{ errors.nodeGroup }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">数量</span>
            <input v-model.trim="form.count" class="text-input" inputmode="numeric" name="count" required :aria-invalid="!!errors.count" :aria-describedby="errors.count ? 'reservation-count-error' : undefined" data-testid="reservation-count" @input="errors.count = undefined" />
            <span v-if="errors.count" id="reservation-count-error" class="lw-form-error">{{ errors.count }}</span>
          </label>
        </div>

        <fieldset class="lw-field reservation-weekdays">
          <legend class="lw-field-label">星期</legend>
          <label v-for="(label, index) in WEEKDAYS" :key="label" class="reservation-weekday">
            <input v-model="weekdays[index]" type="checkbox" name="weekday" :aria-invalid="!!errors.weekdayMask" :aria-describedby="errors.weekdayMask ? 'reservation-days-error' : undefined" :data-testid="`reservation-weekday-${index}`" @change="errors.weekdayMask = undefined" />
            <span>{{ label }}</span>
          </label>
          <span v-if="errors.weekdayMask" id="reservation-days-error" class="lw-form-error">{{ errors.weekdayMask }}</span>
        </fieldset>

        <div class="lw-form-row">
          <label class="lw-field">
            <span class="lw-field-label">开始时间（HH:MM）</span>
            <input v-model.trim="form.startTime" class="text-input lw-mono" name="start" required :aria-invalid="!!errors.startTime" :aria-describedby="errors.startTime ? 'reservation-start-error' : undefined" placeholder="08:00" data-testid="reservation-start" @input="errors.startTime = undefined" />
            <span v-if="errors.startTime" id="reservation-start-error" class="lw-form-error">{{ errors.startTime }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">结束时间（HH:MM）</span>
            <input v-model.trim="form.endTime" class="text-input lw-mono" name="end" required :aria-invalid="!!errors.endTime" :aria-describedby="errors.endTime ? 'reservation-end-error' : undefined" placeholder="09:40" data-testid="reservation-end" @input="errors.endTime = undefined" />
            <span v-if="errors.endTime" id="reservation-end-error" class="lw-form-error">{{ errors.endTime }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">时区</span>
            <AppSelect v-model="form.timezone" name="timezone" aria-label="时区" data-testid="reservation-timezone">
              <option value="Asia/Shanghai">Asia/Shanghai</option>
              <option value="UTC">UTC</option>
            </AppSelect>
          </label>
        </div>

        <div class="lw-actions">
          <button type="submit" class="filled-button" :disabled="busy || loading || !!catalogError" data-testid="reservation-submit">登记并批准新预留</button>
          <button type="button" class="text-button" :disabled="busy" @click="resetForm">清空</button>
        </div>
      </form>
    </section>

    <section class="md-card lw-card" aria-labelledby="reservation-calendar-title">
      <div class="reservation-list-header">
        <h2 id="reservation-calendar-title">预留日历</h2>
        <button type="button" class="text-button small" :disabled="loading || busy" @click="load">刷新</button>
      </div>
      <p class="lw-hint">日历只列未归档课程的待审批、已批准和生效中预留，按各自时区显示。已取消的周期预留保留在「全部预留」中。</p>
      <p v-if="notice" role="status">{{ notice }}</p>
      <DiagnosticBanner v-if="actionError" :diagnostic="actionError" :retryable="false" />
      <AsyncStateView :state="reservations" empty-text="还没有预留。" @retry="load">
        <template #success="{ data }">
          <div class="reservation-calendar">
            <div v-for="(label, index) in WEEKDAYS" :key="label" class="reservation-day" :data-testid="`reservation-day-${index}`">
              <h3>{{ label }}</h3>
              <ul v-if="calendar[index].length" class="reservation-slots">
                <li v-for="reservation in calendar[index]" :key="reservation.id" class="reservation-slot">
                  <span class="reservation-slot__time lw-mono">{{ timeText(reservation.startTime) }} – {{ timeText(reservation.endTime) }}</span>
                  <span>{{ reservation.count }} 台 · {{ reservation.timezone }}</span>
                  <GcpStatusPill :state="reservation.status" :label="STATUS_LABEL[reservation.status] ?? reservation.status" size="sm" />
                  <span class="lw-hint">{{ courseLabel(reservation.courseId) }} · {{ reservation.nodeGroup || '不限节点组' }}</span>
                </li>
              </ul>
              <p v-else class="lw-hint">没有预留</p>
            </div>
          </div>
          <h3>全部预留</h3>
          <p class="lw-hint">撤回待审批申请或取消已批准的预留会结束整条每周安排，不是只跳过本周一次。已有学生环境不会停止。</p>
          <DataTable :columns="columns" :rows="data" aria-label="全部预留">
            <template #courseId="{ row }">{{ courseLabel(row.courseId) }}</template>
            <template #window="{ row }">{{ timeText(row.startTime) }} – {{ timeText(row.endTime) }}（{{ row.timezone }}）</template>
            <template #weekdayMask="{ row }">{{ weekdayText(row.weekdayMask) }}</template>
            <template #count="{ row }">{{ row.count }}</template>
            <template #nodeGroup="{ row }"><code class="lw-mono">{{ row.nodeGroup || '不限节点组' }}</code></template>
            <template #templateVersionId="{ row }">{{ templateLabel(row.templateVersionId) }}</template>
            <template #status="{ row }">
              <GcpStatusPill :state="row.status" :label="STATUS_LABEL[row.status] ?? row.status" size="sm" />
            </template>
            <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
            <template #actions="{ row }">
              <div class="lw-actions">
                <button v-if="allowed(row, 'approve')" type="button" class="text-button small" :disabled="busy || loading" :aria-label="`批准预留：${identify(row)} ${reservationSummary(row)}`" :data-testid="`approve-${row.id}`" @click="ask(row, 'approve')">批准预留</button>
                <button v-if="allowed(row, 'withdraw')" type="button" class="text-button small" :disabled="busy || loading" :aria-label="`撤回申请：${identify(row)} ${reservationSummary(row)}`" :data-testid="`withdraw-${row.id}`" @click="ask(row, 'withdraw')">撤回申请</button>
                <button v-if="allowed(row, 'cancel')" type="button" class="text-button small" :disabled="busy || loading" :aria-label="`取消预留：${identify(row)} ${reservationSummary(row)}`" :data-testid="`cancel-${row.id}`" @click="ask(row, 'cancel')">取消预留</button>
              </div>
            </template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>
    <ConfirmDialog v-bind="confirmation" @cancel="dismiss" @confirm="confirm" />
  </div>
</template>

<script setup lang="ts">
import { computed, nextTick, onMounted, reactive, ref, shallowRef } from 'vue'
import { createReservation, experimentListCourses, listNodeGroups, listReservations, listTemplates } from '@labweaver/client-sdk'
import type { Course, NodeGroup, Reservation, TemplateVersion } from '@labweaver/client-sdk'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { useAuth } from '@/composables/useAuth'
import { reservationDays as WEEKDAYS, reservationStatuses as STATUS_LABEL, reservationSummary, reservationWeekdays as weekdayText, useReservationActions } from '@/composables/useReservationActions'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { collectCursorPages } from '@/utils/cursorPagination'
import { adminFailure } from '@/utils/adminDiagnostics'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { isPlatformAdmin } from '@/utils/navigation'
import { templateVersionLabel } from '@/utils/workspace'

const CLOCK = /^([01]\d|2[0-3]):[0-5]\d(:[0-5]\d)?$/

interface ReservationForm {
  courseId: string
  templateVersionId: string
  nodeGroup: string
  count: string
  startTime: string
  endTime: string
  timezone: string
}
type ReservationErrors = Partial<Record<keyof ReservationForm | 'weekdayMask', string>>

function emptyForm(): ReservationForm {
  return { courseId: '', templateVersionId: '', nodeGroup: '', count: '1', startTime: '', endTime: '', timezone: 'Asia/Shanghai' }
}

const registration = ref<HTMLFormElement>()
const form = reactive<ReservationForm>(emptyForm())
const weekdays = ref<boolean[]>(WEEKDAYS.map(() => false))
const errors = ref<ReservationErrors>({})
const auth = useAuth()
const admin = computed(() => isPlatformAdmin(auth.user.value?.profile))
const loading = ref(false)
const reservations = shallowRef<AsyncState<Reservation[]>>({ kind: 'idle' })
const courses = shallowRef(new Map<string, Course>())
const templates = shallowRef(new Map<string, TemplateVersion>())
const groups = shallowRef<NodeGroup[]>([])
const catalogError = shallowRef<DiagnosticViewModel | null>(null)
const openCourses = computed(() => Array.from(courses.value.values()).filter(course => !course.archivedAt))
const choices = computed(() => Array.from(templates.value.values()).filter(template =>
  template.visibility === 'platform' || (template.visibility === 'course' && template.ownerId === form.courseId),
))
function courseLabel(id: string) {
  const course = courses.value.get(id)
  return course ? [course.name, course.term, course.archivedAt ? '已归档' : ''].filter(Boolean).join(' · ') : shortId(id)
}
function templateLabel(id: string) {
  const template = templates.value.get(id)
  return template ? templateVersionLabel(template) : shortId(id)
}
function identify(row: Reservation) {
  return `${courseLabel(row.courseId)} · ${templateLabel(row.templateVersionId)}`
}
const { allowed, ask, dismiss, confirm, confirmation, busy, actionError, notice } = useReservationActions({
  reservations,
  role: row => admin.value && courses.value.has(row.courseId) && !courses.value.get(row.courseId)?.archivedAt ? 'admin' : null,
  identify,
  refresh: load,
})
const calendar = computed(() => {
  const days = WEEKDAYS.map(() => [] as Reservation[])
  if (reservations.value.kind !== 'success') return days
  for (const row of reservations.value.data) {
    const course = courses.value.get(row.courseId)
    if (!course || course.archivedAt || !['approved', 'active', 'pending'].includes(row.status)) continue
    for (let index = 0; index < 7; index++) if (row.weekdayMask & (1 << index)) days[index].push(row)
  }
  return days
})

const columns: DataTableColumn[] = [
  { key: 'courseId', title: '课程' },
  { key: 'window', title: '时段' },
  { key: 'weekdayMask', title: '星期' },
  { key: 'count', title: '数量', align: 'end' },
  { key: 'nodeGroup', title: '节点分组' },
  { key: 'templateVersionId', title: '模板版本' },
  { key: 'status', title: '状态' },
  { key: 'createdAt', title: '登记时间' },
  { key: 'actions', title: '操作' },
]

function timeText(value: string): string {
  return value.length === 8 && value.endsWith(':00') ? value.slice(0, 5) : value
}

function resetForm() {
  Object.assign(form, emptyForm())
  weekdays.value = WEEKDAYS.map(() => false)
  errors.value = {}
}

function validate(): { body: { courseId: string; templateVersionId: string; nodeGroup: string; count: number; weekdayMask: number; startTime: string; endTime: string; timezone: string } } | { errors: ReservationErrors } {
  const next: ReservationErrors = {}
  if (!openCourses.value.some(item => item.id === form.courseId)) next.courseId = '请选择未归档的课程。'
  if (!choices.value.some(item => item.id === form.templateVersionId)) next.templateVersionId = '请选择平台或本课程的模板版本。'
  if (form.nodeGroup && !groups.value.some(item => item.name === form.nodeGroup)) next.nodeGroup = '请选择现有节点组或不限节点组。'
  const count = /^\d+$/.test(form.count) ? Number(form.count) : null
  if (count === null || count < 1 || count > 1000) next.count = '数量为 1–1000 的整数。'
  const mask = weekdays.value.reduce((total, on, index) => (on ? total | (1 << index) : total), 0)
  if (mask === 0) next.weekdayMask = '至少选择一天。'
  if (!CLOCK.test(form.startTime)) next.startTime = '开始时间写成 HH:MM，例如 08:00。'
  if (!CLOCK.test(form.endTime)) next.endTime = '结束时间写成 HH:MM，例如 09:40。'
  if (!next.startTime && !next.endTime && timeText(form.endTime) <= timeText(form.startTime)) next.endTime = '结束时间必须晚于开始时间。'
  if (Object.keys(next).length > 0 || count === null) return { errors: next }
  return {
    body: {
      courseId: form.courseId,
      templateVersionId: form.templateVersionId,
      nodeGroup: form.nodeGroup,
      count,
      weekdayMask: mask,
      startTime: form.startTime,
      endTime: form.endTime,
      timezone: form.timezone.trim(),
    },
  }
}

async function loadCatalog() {
  catalogError.value = null
  courses.value = new Map()
  try {
    const [coursePage, templatePage, groupResult] = await Promise.all([
      collectCursorPages(cursor => experimentListCourses({ query: { limit: 200, cursor } })),
      collectCursorPages(cursor => listTemplates({ query: { limit: 200, cursor } })),
      listNodeGroups(),
    ])
    courses.value = new Map(coursePage.items.map(item => [item.id, item]))
    templates.value = new Map(templatePage.items.map(item => [item.id, item]))
    if (groupResult.error) throw groupResult.error
    groups.value = groupResult.data.items
  } catch (error) {
    catalogError.value = diagnosticFromError(error, 'RESERVATION_CATALOG_FAILED', '无法读取课程、模板或节点组，请刷新后再登记。')
  }
}
async function loadReservations() {
  reservations.value = { kind: 'loading', message: '加载预留…' }
  try {
    const page = await collectCursorPages(cursor => listReservations({ query: { limit: 200, cursor } }))
    reservations.value = page.items.length ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    reservations.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'RESERVATIONS_LOAD_FAILED', '加载预留失败。') }
  }
}
async function load() {
  if (loading.value) return
  loading.value = true
  try {
    await Promise.all([loadCatalog(), loadReservations()])
  } finally {
    loading.value = false
  }
}

async function submit() {
  if (!admin.value || busy.value || loading.value || catalogError.value) return
  const checked = validate()
  if ('errors' in checked) {
    errors.value = checked.errors
    await nextTick()
    registration.value?.querySelector<HTMLElement>('button[aria-describedby], input[aria-invalid="true"]')?.focus()
    return
  }
  errors.value = {}
  busy.value = true
  actionError.value = null
  notice.value = ''
  try {
    const result = await createReservation({ headers: { 'Idempotency-Key': idempotencyKey() }, body: checked.body })
    if (result.error) throw result.error
    notice.value = `新预留已登记：${identify(result.data)} · ${reservationSummary(result.data)} · ${STATUS_LABEL[result.data.status] ?? result.data.status}。`
    resetForm()
    await loadReservations()
  } catch (error) {
    const diagnostic = adminFailure(error, 'RESERVATION_CREATE_FAILED', '无法确认登记结果，请先刷新核对。').diagnostic
    if (diagnostic.status === 409) {
      diagnostic.nextStep = '请在“全部预留”核对已有记录。重复登记不会批准待审批申请，请直接操作原记录。'
      await loadReservations()
    }
    actionError.value = diagnostic
  } finally {
    busy.value = false
  }
}

onMounted(load)
</script>

<style scoped>
.reservation-list-header {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: var(--space-3);
}
.reservation-weekdays {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-3);
  border: 0;
  padding: 0;
}
.reservation-weekday {
  display: inline-flex;
  align-items: center;
  gap: var(--space-1);
  font: var(--md-sys-body-medium);
}
.reservation-calendar {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(100%, 220px), 1fr));
  gap: var(--space-3);
}
.reservation-day {
  display: grid;
  gap: var(--space-2);
  align-content: start;
  padding: var(--space-3);
  border: 1px solid var(--md-sys-color-outline-variant);
  border-radius: var(--md-sys-shape-medium);
  background: var(--md-sys-color-surface-container-low);
}
.reservation-day h3 { font: var(--md-sys-title-small); }
.reservation-slots { display: grid; gap: var(--space-2); list-style: none; }
.reservation-slot { display: grid; gap: 2px; font: var(--md-sys-body-small); overflow-wrap: anywhere; }
.reservation-slot__time { font-weight: 500; }
</style>
