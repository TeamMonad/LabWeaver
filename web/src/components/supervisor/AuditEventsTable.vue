<template>
  <div class="audit-events">
    <form class="lw-form-row" role="search" aria-label="筛选审计记录" @submit.prevent="load">
      <label class="lw-field">
        <span class="lw-field-label">事件类型</span>
        <input v-model.trim="filters.kind" class="text-input" placeholder="例如 login、operation" data-testid="audit-kind" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">操作者标识</span>
        <input v-model.trim="filters.subject" class="text-input" placeholder="完整的用户标识" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">操作者身份</span>
        <AppSelect v-model="filters.actorKind" aria-label="操作者身份" data-testid="audit-actor-kind">
          <option value="">全部</option>
          <option v-for="kind in ACTOR_KINDS" :key="kind" :value="kind">{{ ACTOR_KIND_LABEL[kind] }}</option>
        </AppSelect>
      </label>
      <label class="lw-field">
        <span class="lw-field-label">开始时间</span>
        <input v-model="filters.from" class="text-input" type="datetime-local" />
      </label>
      <label class="lw-field">
        <span class="lw-field-label">结束时间</span>
        <input v-model="filters.to" class="text-input" type="datetime-local" />
      </label>
      <button type="submit" class="tonal-button small">查询</button>
    </form>
    <AsyncStateView :state="events" empty-text="没有符合条件的审计记录。" @retry="load">
      <template #success="{ data }">
        <DataTable :columns="columns" :rows="data" aria-label="审计记录">
          <template #at="{ row }">{{ formatTimestamp(row.at) }}</template>
          <template #actorKind="{ row }"><span class="lw-badge">{{ ACTOR_KIND_LABEL[row.actorKind as AuditActorKind] ?? row.actorKind }}</span></template>
          <!-- The account name when the actor has one; the subject stays in the tooltip for the subject filter. -->
          <template #actor="{ row }">
            <span v-if="row.actorDisplayName || row.actorUsername" class="audit-events__actor" :title="row.actorSubject" :data-testid="`audit-actor-${row.id}`">
              <span>{{ row.actorDisplayName || row.actorUsername }}</span>
              <code v-if="row.actorDisplayName && row.actorUsername" class="lw-mono lw-hint">{{ row.actorUsername }}</code>
            </span>
            <code v-else class="lw-mono" :data-testid="`audit-actor-${row.id}`">{{ row.actorSubject }}</code>
          </template>
          <template #clientIp="{ row }"><code v-if="row.clientIp" class="lw-mono">{{ row.clientIp }}</code><span v-else>—</span></template>
          <template #kind="{ row }"><code class="lw-mono">{{ row.kind }}</code></template>
          <template #target="{ row }">
            <span class="audit-events__target">
              <span v-if="row.projectId">项目 <code class="lw-mono">{{ shortId(row.projectId) }}</code></span>
              <span v-if="row.object"><code class="lw-mono">{{ row.object }}</code></span>
              <span v-if="!row.projectId && !row.object">—</span>
            </span>
          </template>
          <template #detail="{ row }"><code class="lw-mono audit-events__detail">{{ detailText(row.detail) }}</code></template>
        </DataTable>
        <div v-if="nextCursor" class="lw-load-more">
          <button type="button" class="outlined-button small" :disabled="loadingMore" @click="loadMore">加载更多记录</button>
        </div>
      </template>
    </AsyncStateView>
    <DiagnosticBanner v-if="moreFailure" :diagnostic="moreFailure" @retry="loadMore" />
  </div>
</template>

<script setup lang="ts">
import { onMounted, reactive, ref } from 'vue'
import type { AuditActorKind, AuditEvent } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { readCursorPage, type CursorPageResponse } from '@/utils/cursorPagination'
import { formatTimestamp, shortId } from '@/utils/format'

export interface AuditQuery {
  limit: number
  cursor?: string
  kind?: string
  subject?: string
  actorKind?: AuditActorKind
  from?: string
  to?: string
}

/** Platform-wide (`/api/v1/admin/audit`) or one project's (`/api/v1/projects/{id}/audit`) audit trail. */
const props = defineProps<{ fetchPage: (query: AuditQuery) => Promise<CursorPageResponse<AuditEvent>> }>()

const ACTOR_KIND_LABEL: Record<AuditActorKind, string> = { user: '用户', org_admin: '组织管理员', platform_admin: '平台管理员', service: '服务' }
const ACTOR_KINDS = Object.keys(ACTOR_KIND_LABEL) as AuditActorKind[]

const columns: DataTableColumn[] = [
  { key: 'at', title: '时间' },
  { key: 'actorKind', title: '操作者身份' },
  { key: 'actor', title: '操作者' },
  { key: 'clientIp', title: '来源 IP' },
  { key: 'kind', title: '事件类型' },
  { key: 'target', title: '项目 / 对象' },
  { key: 'detail', title: '详情', truncate: true },
]

const filters = reactive<{ kind: string; subject: string; actorKind: AuditActorKind | ''; from: string; to: string }>({ kind: '', subject: '', actorKind: '', from: '', to: '' })
const events = ref<AsyncState<AuditEvent[]>>({ kind: 'idle' })
const nextCursor = ref<string | null>(null)
const loadingMore = ref(false)
const moreFailure = ref<DiagnosticViewModel | null>(null)
let seen = new Set<string>()
let generation = 0

function detailText(detail: unknown): string {
  if (detail === null || detail === undefined) return '—'
  return typeof detail === 'string' ? detail : JSON.stringify(detail)
}

/** `datetime-local` values are local wall time; the API takes RFC 3339. */
function instant(value: string): string | undefined {
  if (!value) return undefined
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? undefined : date.toISOString()
}

function readPage(cursor: string | undefined) {
  const query: AuditQuery = { limit: 50 }
  if (filters.kind) query.kind = filters.kind
  if (filters.subject) query.subject = filters.subject
  if (filters.actorKind) query.actorKind = filters.actorKind
  const from = instant(filters.from)
  const to = instant(filters.to)
  if (from) query.from = from
  if (to) query.to = to
  return readCursorPage((next) => props.fetchPage(next ? { ...query, cursor: next } : query), cursor, seen)
}

async function load() {
  const current = ++generation
  seen = new Set<string>()
  moreFailure.value = null
  events.value = { kind: 'loading', message: '加载审计记录…' }
  try {
    const page = await readPage(undefined)
    if (current !== generation) return
    nextCursor.value = page.nextCursor
    events.value = page.items.length ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    if (current === generation) events.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'AUDIT_LOAD_FAILED', '加载审计记录失败。') }
  }
}

async function loadMore() {
  const cursor = nextCursor.value
  const loaded = events.value
  if (!cursor || loaded.kind !== 'success') return
  const current = generation
  loadingMore.value = true
  moreFailure.value = null
  try {
    const page = await readPage(cursor)
    if (current !== generation) return
    nextCursor.value = page.nextCursor
    events.value = { kind: 'success', data: [...loaded.data, ...page.items] }
  } catch (error) {
    if (current === generation) moreFailure.value = { ...diagnosticFromError(error, 'AUDIT_MORE_FAILED', '加载更多审计记录失败。'), retryable: true }
  } finally {
    loadingMore.value = false
  }
}

onMounted(load)
</script>

<style scoped>
.audit-events {
  display: grid;
  gap: var(--space-3);
}

.audit-events__target,
.audit-events__actor {
  display: grid;
  gap: 2px;
}

.audit-events__detail {
  font-size: 0.85em;
}
</style>
