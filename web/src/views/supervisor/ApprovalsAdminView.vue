<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>资源审批</h1>
      <p>待审批的申请按提交时间倒序列出。批准会在一个事务内锁定相关资源池、检查余量、写入临时授权并按有效期抬高上限；Credits 申请批准后直接记入该项目的 Credits 账户。决定说明会记录在申请上，申请人可以看到。</p>
    </header>

    <section class="md-card lw-card" aria-labelledby="approvals-title">
      <div class="approvals-header">
        <h2 id="approvals-title">待审批</h2>
        <button type="button" class="text-button small" :disabled="loading" @click="load">刷新</button>
      </div>
      <DiagnosticBanner v-if="outcome" :diagnostic="outcome.diagnostic" :severity="outcome.kind === 'success' ? 'info' : 'error'" />
      <AsyncStateView :state="requests" empty-text="当前没有待审批的申请。" @retry="load">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="data" aria-label="待审批申请">
            <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
            <template #kind="{ row }">{{ KIND_LABEL[row.kind as RequestKind] }}</template>
            <template #target="{ row }">
              <span>{{ TARGET_LABEL[row.target as RequestTarget] }}</span>
              <code class="lw-mono">{{ shortId(row.targetId) }}</code>
            </template>
            <template #requested="{ row }">{{ requestedText(row.requested) }}</template>
            <template #durationSeconds="{ row }">{{ row.durationSeconds ? `${Math.round(row.durationSeconds / 86400)} 天` : '—' }}</template>
            <template #reason="{ row }">{{ row.reason }}</template>
            <template #requestedBy="{ row }"><code class="lw-mono">{{ row.requestedBy }}</code></template>
            <template #actions="{ row }">
              <button type="button" class="filled-button small" :disabled="acting" :data-testid="`approval-approve-${row.id}`" @click="openDecision(row, 'approve')">批准</button>
              <button type="button" class="outlined-button small danger-button" :disabled="acting" :data-testid="`approval-reject-${row.id}`" @click="openDecision(row, 'reject')">拒绝</button>
            </template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>

    <FormDialog
      :open="pending !== null"
      :title="pending?.action === 'approve' ? '批准申请' : '拒绝申请'"
      :busy="acting"
      @close="closeDecision"
    >
      <form id="approval-decision-form" class="lw-form" novalidate @submit.prevent="decide">
        <p v-if="pending" class="lw-hint">
          {{ KIND_LABEL[pending.request.kind] }} · {{ TARGET_LABEL[pending.request.target] }}
          <code class="lw-mono">{{ pending.request.targetId }}</code> · {{ requestedText(pending.request.requested) }}
        </p>
        <label class="lw-field">
          <span class="lw-field-label">决定说明（可选，申请人可见）</span>
          <textarea v-model="note" class="text-input" rows="3" maxlength="2000" data-testid="approval-note" />
        </label>
        <p v-if="pending?.action === 'approve'" class="lw-hint">批准后不能撤销；配额的临时授权会在有效期结束后自动回落。</p>
      </form>
      <template #actions>
        <button type="button" class="text-button" :disabled="acting" @click="closeDecision">取消</button>
        <button type="submit" form="approval-decision-form" class="filled-button" :disabled="acting" data-testid="approval-confirm">
          {{ pending?.action === 'approve' ? '确认批准' : '确认拒绝' }}
        </button>
      </template>
    </FormDialog>
  </div>
</template>

<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { approveResourceRequest, listResourceRequests, rejectResourceRequest } from '@labweaver/client-sdk'
import type { RequestKind, RequestTarget, RequestedResources, ResourceRequest } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'

const KIND_LABEL: Record<RequestKind, string> = { quota: '临时配额', credits: 'Credits', reservation: '课堂预留' }
const TARGET_LABEL: Record<RequestTarget, string> = { project: '项目', course: '课程', organization: '组织' }
/** The contract types only `cursor` and `limit`; the backend reads this selector from the query string. */
const TO_APPROVE_QUERY = { toApprove: 'true' } as unknown as Record<string, string>

const requests = ref<AsyncState<ResourceRequest[]>>({ kind: 'idle' })
const loading = ref(false)
const acting = ref(false)
const pending = ref<{ request: ResourceRequest; action: 'approve' | 'reject' } | null>(null)
const note = ref('')
const outcome = ref<{ kind: 'success' | 'error'; diagnostic: DiagnosticViewModel } | null>(null)

const columns: DataTableColumn[] = [
  { key: 'createdAt', title: '提交时间' },
  { key: 'kind', title: '类型' },
  { key: 'target', title: '对象' },
  { key: 'requested', title: '申请数量' },
  { key: 'durationSeconds', title: '有效期' },
  { key: 'reason', title: '理由' },
  { key: 'requestedBy', title: '申请人', truncate: true },
  { key: 'actions', title: '操作' },
]

function requestedText(requested: RequestedResources): string {
  const parts: string[] = []
  if (requested.credits) parts.push(`${requested.credits} Credits`)
  if (requested.cpu) parts.push(`CPU ${requested.cpu}`)
  if (requested.memory) parts.push(`内存 ${requested.memory}`)
  if (requested.storageGib) parts.push(`存储 ${requested.storageGib} GiB`)
  if (requested.gpu) parts.push(`GPU ${requested.gpu}`)
  if (requested.vmCount) parts.push(`VM ${requested.vmCount}`)
  return parts.length ? parts.join(' · ') : '—'
}

async function load() {
  loading.value = true
  requests.value = { kind: 'loading', message: '加载待审批申请…' }
  try {
    const result = await listResourceRequests({ query: { limit: 100, ...TO_APPROVE_QUERY } })
    if (result.error) {
      requests.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'APPROVALS_LOAD_FAILED', '加载待审批申请失败。') }
      return
    }
    requests.value = result.data.items.length ? { kind: 'success', data: result.data.items } : { kind: 'empty' }
  } finally {
    loading.value = false
  }
}

function openDecision(request: ResourceRequest, action: 'approve' | 'reject') {
  pending.value = { request, action }
  note.value = ''
}

function closeDecision() {
  if (acting.value) return
  pending.value = null
}

async function decide() {
  const current = pending.value
  if (!current) return
  acting.value = true
  outcome.value = null
  try {
    const options = { path: { id: current.request.id }, headers: { 'Idempotency-Key': idempotencyKey() }, body: { note: note.value.trim() || null } }
    const result = current.action === 'approve' ? await approveResourceRequest(options) : await rejectResourceRequest(options)
    if (result.error) {
      outcome.value = { kind: 'error', diagnostic: adminFailure(result.error, 'APPROVAL_DECISION_FAILED', '提交决定失败。').diagnostic }
      return
    }
    outcome.value = {
      kind: 'success',
      diagnostic: makeDiagnostic('APPROVAL_DECIDED', current.action === 'approve' ? '申请已批准。' : '申请已拒绝。'),
    }
    pending.value = null
    await load()
  } finally {
    acting.value = false
  }
}

onMounted(load)
</script>

<style scoped>
.approvals-header {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: var(--space-3);
}
</style>
