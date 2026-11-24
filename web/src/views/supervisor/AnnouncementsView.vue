<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>公告</h1>
      <p>公告在生效期间显示为全站横幅；发布时平台给全部正常账号写一条通知。会停止或重启用户环境的维护公告须至少提前 24 小时开始，否则必须填写紧急原因。</p>
    </header>

    <section class="md-card lw-card" aria-labelledby="announcement-create-title">
      <h2 id="announcement-create-title">发布公告</h2>
      <form class="lw-form" @submit.prevent="create">
        <label class="lw-field">
          <span class="lw-field-label">标题</span>
          <input v-model.trim="form.title" class="text-input" maxlength="200" data-testid="announcement-title" />
        </label>
        <label class="lw-field">
          <span class="lw-field-label">内容</span>
          <textarea v-model="form.body" class="text-input" rows="4" maxlength="10000" data-testid="announcement-body" />
        </label>
        <div class="lw-form-row">
          <label class="lw-field">
            <span class="lw-field-label">开始时间</span>
            <input v-model="form.startsAt" class="text-input" type="datetime-local" data-testid="announcement-starts" />
          </label>
          <label class="lw-field">
            <span class="lw-field-label">结束时间</span>
            <input v-model="form.endsAt" class="text-input" type="datetime-local" data-testid="announcement-ends" />
          </label>
        </div>
        <label class="announcement-check">
          <input v-model="form.disruptive" type="checkbox" />
          <span>会停止或重启用户环境（维护）</span>
        </label>
        <label v-if="needsReason" class="lw-field">
          <span class="lw-field-label">紧急原因（维护开始时间不足 24 小时，必须填写）</span>
          <input v-model.trim="form.emergencyReason" class="text-input" maxlength="2000" data-testid="announcement-reason" />
        </label>
        <p v-if="formError" class="lw-form-error" role="alert">{{ formError }}</p>
        <div class="lw-actions">
          <button type="submit" class="filled-button" :disabled="sending" data-testid="announcement-create">发布</button>
        </div>
        <DiagnosticBanner v-if="outcome" :diagnostic="outcome.diagnostic" :severity="outcome.kind === 'success' ? 'info' : 'error'" />
      </form>
    </section>

    <section class="md-card lw-card" aria-labelledby="announcement-list-title">
      <h2 id="announcement-list-title">全部公告</h2>
      <AsyncStateView :state="items" empty-text="还没有公告。" @retry="load">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="data" aria-label="公告">
            <template #title="{ row }">
              <span class="announcement-title">
                <strong>{{ row.title }}</strong>
                <span class="lw-hint lw-pre">{{ row.body }}</span>
              </span>
            </template>
            <template #period="{ row }">{{ formatTimestamp(row.startsAt) }} – {{ formatTimestamp(row.endsAt) }}</template>
            <template #kind="{ row }">
              <span v-if="row.disruptive" class="lw-badge">维护</span>
              <span v-if="row.emergencyReason" class="lw-hint">紧急：{{ row.emergencyReason }}</span>
              <span v-if="!row.disruptive">一般</span>
            </template>
            <template #state="{ row }">{{ stateLabel(row) }}</template>
            <template #actions="{ row }">
              <button v-if="!row.withdrawnAt && Date.parse(row.endsAt) > Date.now()" type="button" class="text-button small error" @click="pendingWithdraw = row">撤回</button>
            </template>
          </DataTable>
          <div v-if="nextCursor" class="lw-load-more">
            <button type="button" class="outlined-button small" @click="loadMore">加载更多</button>
          </div>
        </template>
      </AsyncStateView>
    </section>

    <ConfirmDialog
      :open="Boolean(pendingWithdraw)"
      title="撤回公告？"
      :description="`撤回后「${pendingWithdraw?.title ?? ''}」的横幅立即消失；已发出的通知保留。`"
      confirm-text="撤回"
      severity="error"
      @confirm="withdraw"
      @cancel="pendingWithdraw = null"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, reactive, ref, shallowRef } from 'vue'
import { createAnnouncement, listAnnouncements, withdrawAnnouncement } from '@labweaver/client-sdk'
import type { Announcement } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { useCurrentAnnouncements } from '@/composables/useAccount'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { readCursorPage } from '@/utils/cursorPagination'
import { formatTimestamp, idempotencyKey } from '@/utils/format'

const DAY_MS = 24 * 60 * 60 * 1000

const columns: DataTableColumn[] = [
  { key: 'title', title: '公告' },
  { key: 'period', title: '时间' },
  { key: 'kind', title: '类型' },
  { key: 'state', title: '状态' },
  { key: 'actions', title: '操作' },
]

const form = reactive({ title: '', body: '', startsAt: '', endsAt: '', disruptive: false, emergencyReason: '' })
const formError = ref('')
const sending = ref(false)
const outcome = ref<{ kind: 'success' | 'error'; diagnostic: DiagnosticViewModel } | null>(null)
const items = ref<AsyncState<Announcement[]>>({ kind: 'idle' })
const nextCursor = ref<string | null>(null)
const pendingWithdraw = shallowRef<Announcement | null>(null)
// The site banner shows the same announcements; it follows a publish or withdraw at once.
const { refresh: refreshBanner } = useCurrentAnnouncements()
let seen = new Set<string>()

const needsReason = computed(() => {
  if (!form.disruptive) return false
  const start = Date.parse(form.startsAt)
  return Number.isNaN(start) || start < Date.now() + DAY_MS
})

function stateLabel(announcement: Announcement): string {
  if (announcement.withdrawnAt) return `已撤回（${formatTimestamp(announcement.withdrawnAt)}）`
  const now = Date.now()
  if (Date.parse(announcement.endsAt) <= now) return '已结束'
  return Date.parse(announcement.startsAt) > now ? '未开始' : '生效中'
}

function readPage(cursor: string | undefined) {
  return readCursorPage((next) => listAnnouncements({ query: { limit: 50, ...(next ? { cursor: next } : {}) } }), cursor, seen)
}

async function load() {
  seen = new Set<string>()
  items.value = { kind: 'loading' }
  try {
    const page = await readPage(undefined)
    nextCursor.value = page.nextCursor
    items.value = page.items.length ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    items.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'ANNOUNCEMENTS_LOAD_FAILED', '加载公告失败。') }
  }
}

async function loadMore() {
  const loaded = items.value
  if (!nextCursor.value || loaded.kind !== 'success') return
  try {
    const page = await readPage(nextCursor.value)
    nextCursor.value = page.nextCursor
    items.value = { kind: 'success', data: [...loaded.data, ...page.items] }
  } catch (error) {
    outcome.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'ANNOUNCEMENTS_MORE_FAILED', '加载更多公告失败。') }
  }
}

async function create() {
  formError.value = ''
  outcome.value = null
  const startsAt = Date.parse(form.startsAt)
  const endsAt = Date.parse(form.endsAt)
  if (!form.title || !form.body.trim()) formError.value = '请填写标题和内容。'
  else if (Number.isNaN(startsAt) || Number.isNaN(endsAt)) formError.value = '请选择开始和结束时间。'
  else if (endsAt <= startsAt) formError.value = '结束时间必须晚于开始时间。'
  else if (needsReason.value && !form.emergencyReason) formError.value = '维护公告开始时间不足 24 小时，必须填写紧急原因。'
  if (formError.value) return
  sending.value = true
  try {
    const result = await createAnnouncement({
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: {
        title: form.title,
        body: form.body.trim(),
        startsAt: new Date(startsAt).toISOString(),
        endsAt: new Date(endsAt).toISOString(),
        disruptive: form.disruptive,
        emergencyReason: needsReason.value ? form.emergencyReason : null,
      },
    })
    if (result.error) {
      outcome.value = { kind: 'error', diagnostic: adminFailure(result.error, 'ANNOUNCEMENT_CREATE_FAILED', '发布公告失败。').diagnostic }
      return
    }
    outcome.value = { kind: 'success', diagnostic: makeDiagnostic('ANNOUNCEMENT_CREATED', `公告「${result.data.title}」已发布。`) }
    Object.assign(form, { title: '', body: '', startsAt: '', endsAt: '', disruptive: false, emergencyReason: '' })
    await Promise.all([load(), refreshBanner()])
  } finally {
    sending.value = false
  }
}

async function withdraw() {
  const announcement = pendingWithdraw.value
  pendingWithdraw.value = null
  if (!announcement) return
  const result = await withdrawAnnouncement({ path: { id: announcement.id }, headers: { 'Idempotency-Key': idempotencyKey() } })
  if (result.error) {
    outcome.value = { kind: 'error', diagnostic: adminFailure(result.error, 'ANNOUNCEMENT_WITHDRAW_FAILED', '撤回公告失败。').diagnostic }
    return
  }
  await Promise.all([load(), refreshBanner()])
}

onMounted(load)
</script>

<style scoped>
.announcement-check {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  font: var(--md-sys-body-medium);
}

.announcement-title {
  display: grid;
  gap: 2px;
}
</style>
