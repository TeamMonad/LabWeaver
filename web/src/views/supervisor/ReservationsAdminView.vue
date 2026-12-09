<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>课堂预留</h1>
      <p>预留按课程、星期和时间段登记：到点前平台在预留节点分组上占住相应数量的容量，学生启动环境时占用其中一份。平台管理员登记的预留直接生效，其他身份登记的预留进入待审批。同一课程、星期和时间段不能重复登记。</p>
    </header>

    <DiagnosticBanner v-if="outcome" :diagnostic="outcome.diagnostic" :severity="outcome.kind === 'success' ? 'info' : 'error'" />

    <section class="md-card lw-card" aria-labelledby="reservation-create-title">
      <h2 id="reservation-create-title">新建预留</h2>
      <form class="lw-form" novalidate @submit.prevent="submit">
        <div class="lw-form-row">
          <label class="lw-field lw-field--wide">
            <span class="lw-field-label">课程 ID</span>
            <input v-model.trim="form.courseId" class="text-input lw-mono" placeholder="课程的 UUID" data-testid="reservation-course" />
            <span v-if="errors.courseId" class="lw-form-error">{{ errors.courseId }}</span>
          </label>
          <label class="lw-field lw-field--wide">
            <span class="lw-field-label">模板版本 ID</span>
            <input v-model.trim="form.templateVersionId" class="text-input lw-mono" placeholder="环境模板版本的 UUID" data-testid="reservation-template" />
            <span v-if="errors.templateVersionId" class="lw-form-error">{{ errors.templateVersionId }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">节点分组</span>
            <input v-model.trim="form.nodeGroup" class="text-input lw-mono" placeholder="例如 gpu" data-testid="reservation-node-group" />
            <span v-if="errors.nodeGroup" class="lw-form-error">{{ errors.nodeGroup }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">数量</span>
            <input v-model.trim="form.count" class="text-input" inputmode="numeric" data-testid="reservation-count" />
            <span v-if="errors.count" class="lw-form-error">{{ errors.count }}</span>
          </label>
        </div>

        <fieldset class="lw-field reservation-weekdays">
          <legend class="lw-field-label">星期</legend>
          <label v-for="(label, index) in WEEKDAYS" :key="label" class="reservation-weekday">
            <input v-model="weekdays[index]" type="checkbox" :data-testid="`reservation-weekday-${index}`" />
            <span>{{ label }}</span>
          </label>
          <span v-if="errors.weekdayMask" class="lw-form-error">{{ errors.weekdayMask }}</span>
        </fieldset>

        <div class="lw-form-row">
          <label class="lw-field">
            <span class="lw-field-label">开始时间（HH:MM）</span>
            <input v-model.trim="form.startTime" class="text-input lw-mono" placeholder="08:00" data-testid="reservation-start" />
            <span v-if="errors.startTime" class="lw-form-error">{{ errors.startTime }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">结束时间（HH:MM）</span>
            <input v-model.trim="form.endTime" class="text-input lw-mono" placeholder="09:40" data-testid="reservation-end" />
            <span v-if="errors.endTime" class="lw-form-error">{{ errors.endTime }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">时区</span>
            <input v-model.trim="form.timezone" class="text-input lw-mono" data-testid="reservation-timezone" />
            <span v-if="errors.timezone" class="lw-form-error">{{ errors.timezone }}</span>
          </label>
        </div>

        <div class="lw-actions">
          <button type="submit" class="filled-button" :disabled="submitting" data-testid="reservation-submit">登记预留</button>
          <button type="button" class="text-button" :disabled="submitting" @click="resetForm">清空</button>
        </div>
      </form>
    </section>

    <section class="md-card lw-card" aria-labelledby="reservation-calendar-title">
      <div class="reservation-list-header">
        <h2 id="reservation-calendar-title">预留日历</h2>
        <button type="button" class="text-button small" :disabled="loading" @click="load">刷新</button>
      </div>
      <p class="lw-hint">按星期列出每个预留的时间段、数量和状态；星期位从周一算起（掩码第 1 位是周一）。</p>
      <AsyncStateView :state="reservations" empty-text="还没有预留。" @retry="load">
        <template #success="{ data }">
          <div class="reservation-calendar">
            <div v-for="(label, index) in WEEKDAYS" :key="label" class="reservation-day" :data-testid="`reservation-day-${index}`">
              <h3>{{ label }}</h3>
              <ul v-if="byWeekday(data, index).length" class="reservation-slots">
                <li v-for="reservation in byWeekday(data, index)" :key="`${reservation.id}:${index}`" class="reservation-slot">
                  <span class="reservation-slot__time lw-mono">{{ timeText(reservation.startTime) }} – {{ timeText(reservation.endTime) }}</span>
                  <span>{{ reservation.count }} 台 · {{ reservation.timezone }}</span>
                  <GcpStatusPill :state="reservation.status" :label="STATUS_LABEL[reservation.status] ?? reservation.status" size="sm" />
                  <span class="lw-hint">课程 <code class="lw-mono">{{ shortId(reservation.courseId) }}</code> · 分组 <code class="lw-mono">{{ reservation.nodeGroup }}</code></span>
                </li>
              </ul>
              <p v-else class="lw-hint">没有预留</p>
            </div>
          </div>
          <h3>全部预留</h3>
          <DataTable :columns="columns" :rows="data" aria-label="全部预留">
            <template #courseId="{ row }"><code class="lw-mono">{{ shortId(row.courseId) }}</code></template>
            <template #window="{ row }">{{ timeText(row.startTime) }} – {{ timeText(row.endTime) }}（{{ row.timezone }}）</template>
            <template #weekdayMask="{ row }">{{ weekdayText(row.weekdayMask) }}</template>
            <template #count="{ row }">{{ row.count }}</template>
            <template #nodeGroup="{ row }"><code class="lw-mono">{{ row.nodeGroup }}</code></template>
            <template #templateVersionId="{ row }"><code class="lw-mono">{{ shortId(row.templateVersionId) }}</code></template>
            <template #status="{ row }">
              <GcpStatusPill :state="row.status" :label="STATUS_LABEL[row.status] ?? row.status" size="sm" />
            </template>
            <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>
  </div>
</template>

<script setup lang="ts">
import { onMounted, reactive, ref } from 'vue'
import { createReservation, listReservations } from '@labweaver/client-sdk'
import type { Reservation } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { nodeGroupError } from '@/utils/nodes'

/** Bit `index` of `weekdayMask` selects `WEEKDAYS[index]`; bit 0 is Monday. */
const WEEKDAYS = ['周一', '周二', '周三', '周四', '周五', '周六', '周日'] as const
const STATUS_LABEL: Record<string, string> = {
  pending: '待审批',
  approved: '已批准',
  rejected: '已拒绝',
  cancelled: '已取消',
  active: '生效中',
  completed: '已结束',
}
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i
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

const form = reactive<ReservationForm>(emptyForm())
const weekdays = ref<boolean[]>(WEEKDAYS.map(() => false))
const errors = ref<ReservationErrors>({})
const submitting = ref(false)
const loading = ref(false)
const outcome = ref<{ kind: 'success' | 'error'; diagnostic: DiagnosticViewModel } | null>(null)
const reservations = ref<AsyncState<Reservation[]>>({ kind: 'idle' })

const columns: DataTableColumn[] = [
  { key: 'courseId', title: '课程' },
  { key: 'window', title: '时段' },
  { key: 'weekdayMask', title: '星期' },
  { key: 'count', title: '数量', align: 'end' },
  { key: 'nodeGroup', title: '节点分组' },
  { key: 'templateVersionId', title: '模板版本' },
  { key: 'status', title: '状态' },
  { key: 'createdAt', title: '登记时间' },
]

function timeText(value: string): string {
  if (!value) return '—'
  const match = /(\d{2}:\d{2})/.exec(value)
  return match ? match[1] : value
}

function weekdayText(mask: number): string {
  const days = WEEKDAYS.filter((_, index) => (mask & (1 << index)) !== 0)
  return days.length === WEEKDAYS.length ? '每天' : days.join('、') || '—'
}

function byWeekday(rows: readonly Reservation[], index: number): Reservation[] {
  return rows.filter((row) => (row.weekdayMask & (1 << index)) !== 0)
}

function resetForm() {
  Object.assign(form, emptyForm())
  weekdays.value = WEEKDAYS.map(() => false)
  errors.value = {}
}

function validate(): { body: { courseId: string; templateVersionId: string; nodeGroup: string; count: number; weekdayMask: number; startTime: string; endTime: string; timezone: string } } | { errors: ReservationErrors } {
  const next: ReservationErrors = {}
  if (!UUID.test(form.courseId)) next.courseId = '请填写课程的完整 UUID。'
  if (!UUID.test(form.templateVersionId)) next.templateVersionId = '请填写模板版本的完整 UUID。'
  const groupError = nodeGroupError(form.nodeGroup)
  if (groupError) next.nodeGroup = groupError
  const count = /^\d+$/.test(form.count) ? Number(form.count) : null
  if (count === null || count < 1 || count > 1000) next.count = '数量为 1–1000 的整数。'
  const mask = weekdays.value.reduce((total, on, index) => (on ? total | (1 << index) : total), 0)
  if (mask === 0) next.weekdayMask = '至少选择一天。'
  if (!CLOCK.test(form.startTime)) next.startTime = '开始时间写成 HH:MM，例如 08:00。'
  if (!CLOCK.test(form.endTime)) next.endTime = '结束时间写成 HH:MM，例如 09:40。'
  if (!next.startTime && !next.endTime && form.endTime <= form.startTime) next.endTime = '结束时间必须晚于开始时间。'
  if (!form.timezone.trim()) next.timezone = '请填写时区。'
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

async function load() {
  loading.value = true
  reservations.value = { kind: 'loading', message: '加载预留…' }
  try {
    const result = await listReservations({ query: { limit: 200 } })
    if (result.error) {
      reservations.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'RESERVATIONS_LOAD_FAILED', '加载预留失败。') }
      return
    }
    reservations.value = result.data.items.length ? { kind: 'success', data: result.data.items } : { kind: 'empty' }
  } finally {
    loading.value = false
  }
}

async function submit() {
  const checked = validate()
  if ('errors' in checked) {
    errors.value = checked.errors
    return
  }
  errors.value = {}
  submitting.value = true
  outcome.value = null
  try {
    const result = await createReservation({ headers: { 'Idempotency-Key': idempotencyKey() }, body: checked.body })
    if (result.error) {
      outcome.value = { kind: 'error', diagnostic: adminFailure(result.error, 'RESERVATION_CREATE_FAILED', '登记预留失败。').diagnostic }
      return
    }
    outcome.value = {
      kind: 'success',
      diagnostic: makeDiagnostic('RESERVATION_CREATED', result.data.status === 'approved' ? '预留已登记并生效。' : '预留已登记，等待平台管理员审批。'),
    }
    resetForm()
    await load()
  } finally {
    submitting.value = false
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
  grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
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
.reservation-slot { display: grid; gap: 2px; font: var(--md-sys-body-small); }
.reservation-slot__time { font-weight: 500; }
</style>
