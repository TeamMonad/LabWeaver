<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>资源申请</h1>
      <p>申请会送到目标所属组织的管理员；组织资源池没有余量时逐级上送到平台管理员。批准后配额只在申请的有效期内生效，到期后平台自动把上限降回去——已经在运行的机器不会停止，只是不能再新建或重启。</p>
    </header>

    <section class="md-card lw-card" aria-labelledby="request-form-title">
      <h2 id="request-form-title">新建申请</h2>
      <form class="lw-form" novalidate @submit.prevent="submit">
        <div class="lw-form-row">
          <label class="lw-field">
            <span class="lw-field-label">申请类型</span>
            <AppSelect v-model="form.kind" aria-label="申请类型" data-testid="request-kind">
              <option value="quota">临时配额</option>
              <option value="credits">Credits</option>
              <option value="reservation">课堂预留</option>
            </AppSelect>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">申请对象</span>
            <AppSelect v-model="form.target" aria-label="申请对象" data-testid="request-target">
              <option value="project">项目</option>
              <option value="course">课程</option>
              <option value="organization">组织</option>
            </AppSelect>
          </label>
          <label class="lw-field lw-field--wide">
            <span class="lw-field-label">{{ targetLabel }} ID</span>
            <input v-model.trim="form.targetId" class="text-input lw-mono" :placeholder="`${targetLabel}的 UUID`" data-testid="request-target-id" />
            <span v-if="errors.targetId" class="lw-form-error">{{ errors.targetId }}</span>
          </label>
        </div>

        <div v-if="form.kind === 'credits'" class="lw-form-row">
          <label class="lw-field">
            <span class="lw-field-label">Credits 数量</span>
            <input v-model.trim="form.credits" class="text-input lw-mono" inputmode="decimal" placeholder="例如 100" data-testid="request-credits" />
            <span v-if="errors.credits" class="lw-form-error">{{ errors.credits }}</span>
          </label>
        </div>
        <div v-else class="lw-form-row">
          <label class="lw-field">
            <span class="lw-field-label">CPU（核，或带 m 的毫核）</span>
            <input v-model.trim="form.cpu" class="text-input lw-mono" placeholder="例如 4 或 500m" data-testid="request-cpu" />
            <span v-if="errors.cpu" class="lw-form-error">{{ errors.cpu }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">内存（如 8Gi）</span>
            <input v-model.trim="form.memory" class="text-input lw-mono" placeholder="例如 8Gi" data-testid="request-memory" />
            <span v-if="errors.memory" class="lw-form-error">{{ errors.memory }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">存储（GiB）</span>
            <input v-model.trim="form.storageGib" class="text-input" inputmode="numeric" placeholder="0" data-testid="request-storage" />
            <span v-if="errors.storageGib" class="lw-form-error">{{ errors.storageGib }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">GPU（块）</span>
            <input v-model.trim="form.gpu" class="text-input" inputmode="numeric" placeholder="0" data-testid="request-gpu" />
            <span v-if="errors.gpu" class="lw-form-error">{{ errors.gpu }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">VM 数量</span>
            <input v-model.trim="form.vmCount" class="text-input" inputmode="numeric" placeholder="0" data-testid="request-vm-count" />
            <span v-if="errors.vmCount" class="lw-form-error">{{ errors.vmCount }}</span>
          </label>
        </div>

        <div class="lw-form-row">
          <label class="lw-field">
            <span class="lw-field-label">有效期（天）</span>
            <input v-model.trim="form.durationDays" class="text-input" inputmode="numeric" data-testid="request-duration" />
            <span v-if="errors.durationDays" class="lw-form-error">{{ errors.durationDays }}</span>
          </label>
          <label class="lw-field lw-field--wide">
            <span class="lw-field-label">申请理由</span>
            <textarea v-model="form.reason" class="text-input" rows="3" maxlength="2000" data-testid="request-reason" />
            <span v-if="errors.reason" class="lw-form-error">{{ errors.reason }}</span>
          </label>
        </div>

        <p class="lw-hint">
          {{ form.kind === 'credits' ? 'Credits 批准后直接记入该项目的 Credits 账户。' : form.kind === 'quota' ? '配额至少要填一项数量；不填的维度按 0 计算。' : '课堂预留申请由平台管理员在“课堂预留”页登记；这里的数量只作为申请说明。' }}
          有效期不填时按 7 天计算。
        </p>
        <div class="lw-actions">
          <button type="submit" class="filled-button" :disabled="submitting" data-testid="request-submit">提交申请</button>
          <button type="button" class="text-button" :disabled="submitting" @click="resetForm">清空</button>
        </div>
        <DiagnosticBanner v-if="outcome" :diagnostic="outcome.diagnostic" :severity="outcome.kind === 'success' ? 'info' : 'error'" />
      </form>
    </section>

    <section class="md-card lw-card" aria-labelledby="request-list-title">
      <div class="request-list-header">
        <h2 id="request-list-title">我的申请</h2>
        <button type="button" class="text-button small" :disabled="loadingRequests" @click="load">刷新</button>
      </div>
      <AsyncStateView :state="requests" empty-text="你还没有提交过申请。" @retry="load">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="data" aria-label="我的申请">
            <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
            <template #kind="{ row }">{{ KIND_LABEL[row.kind as RequestKind] }}</template>
            <template #target="{ row }">
              <span>{{ TARGET_LABEL[row.target as RequestTarget] }}</span>
              <code class="lw-mono">{{ shortId(row.targetId) }}</code>
            </template>
            <template #requested="{ row }">{{ requestedText(row.requested) }}</template>
            <template #durationSeconds="{ row }">{{ row.durationSeconds ? `${Math.round(row.durationSeconds / 86400)} 天` : '—' }}</template>
            <template #status="{ row }">
              <GcpStatusPill :state="row.status" :label="STATUS_LABEL[row.status as RequestStatus]" size="sm" />
            </template>
            <template #decision="{ row }">
              <span v-if="row.decisionNote">{{ row.decisionNote }}</span>
              <span v-else-if="row.decidedAt">{{ formatTimestamp(row.decidedAt) }}</span>
              <span v-else>—</span>
            </template>
            <template #actions="{ row }">
              <button
                v-if="row.status === 'pending'"
                type="button"
                class="text-button small error"
                :disabled="cancelling === row.id"
                :data-testid="`request-cancel-${row.id}`"
                @click="cancel(row)"
              >取消</button>
              <span v-else>—</span>
            </template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, reactive, ref } from 'vue'
import { cancelResourceRequest, createResourceRequest, listResourceRequests } from '@labweaver/client-sdk'
import type { RequestKind, RequestStatus, RequestTarget, RequestedResources, ResourceRequest } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { validCpuQuantity, validMemoryQuantity } from '@/utils/quantity'

const KIND_LABEL: Record<RequestKind, string> = { quota: '临时配额', credits: 'Credits', reservation: '课堂预留' }
const TARGET_LABEL: Record<RequestTarget, string> = { project: '项目', course: '课程', organization: '组织' }
const STATUS_LABEL: Record<RequestStatus, string> = { pending: '待审批', approved: '已批准', rejected: '已拒绝', cancelled: '已取消' }
const MAX_DAYS = 365
const MINE_QUERY = { mine: 'true' } as unknown as Record<string, string>
const DEFAULT_DAYS = 7

interface RequestForm {
  kind: RequestKind
  target: RequestTarget
  targetId: string
  cpu: string
  memory: string
  storageGib: string
  gpu: string
  vmCount: string
  credits: string
  durationDays: string
  reason: string
}
type RequestErrors = Partial<Record<keyof RequestForm, string>>

function emptyForm(): RequestForm {
  return { kind: 'quota', target: 'project', targetId: '', cpu: '', memory: '', storageGib: '', gpu: '', vmCount: '', credits: '', durationDays: String(DEFAULT_DAYS), reason: '' }
}

const form = reactive<RequestForm>(emptyForm())
const errors = ref<RequestErrors>({})
const submitting = ref(false)
const cancelling = ref<string | null>(null)
const outcome = ref<{ kind: 'success' | 'error'; diagnostic: DiagnosticViewModel } | null>(null)
const requests = ref<AsyncState<ResourceRequest[]>>({ kind: 'idle' })
const loadingRequests = ref(false)

const columns: DataTableColumn[] = [
  { key: 'createdAt', title: '提交时间' },
  { key: 'kind', title: '类型' },
  { key: 'target', title: '对象' },
  { key: 'requested', title: '申请数量' },
  { key: 'durationSeconds', title: '有效期' },
  { key: 'reason', title: '理由', truncate: true },
  { key: 'status', title: '状态' },
  { key: 'decision', title: '决定说明', truncate: true },
  { key: 'actions', title: '操作' },
]

const targetLabel = computed(() => TARGET_LABEL[form.target])

function boundedCount(value: string, max: number): number | null {
  if (!/^\d+$/.test(value)) return null
  const parsed = Number(value)
  return parsed <= max ? parsed : null
}

/** A fixed-decimal Credits amount: the ledger stores six decimals and refuses anything else. */
function validCredits(value: string): boolean {
  return /^\d+(\.\d{1,6})?$/.test(value) && value.length <= 40
}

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

function validate(): { body: { kind: RequestKind; target: RequestTarget; targetId: string; requested: RequestedResources; durationSeconds: number; reason: string } } | { errors: RequestErrors } {
  const next: RequestErrors = {}
  if (!/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(form.targetId)) {
    next.targetId = `请填写${targetLabel.value}的完整 UUID。`
  }
  if (!form.reason.trim()) next.reason = '请填写申请理由。'
  const days = boundedCount(form.durationDays, MAX_DAYS)
  if (days === null || days < 1) next.durationDays = `有效期为 1–${MAX_DAYS} 天的整数。`

  const requested: RequestedResources = {}
  if (form.kind === 'credits') {
    if (!validCredits(form.credits.trim())) next.credits = 'Credits 为非负数，最多 6 位小数，例如 100 或 12.5。'
    else requested.credits = form.credits.trim()
  } else {
    const cpu = form.cpu.trim()
    const memory = form.memory.trim()
    const storage = form.storageGib.trim() || '0'
    const gpu = form.gpu.trim() || '0'
    const vmCount = form.vmCount.trim() || '0'
    if (cpu && !validCpuQuantity(cpu)) next.cpu = 'CPU 为正整数核或毫核，例如 4 或 500m。'
    if (memory && !validMemoryQuantity(memory)) next.memory = '内存为正整数，可带 Ki/Mi/Gi/Ti，例如 8Gi。'
    if (boundedCount(storage, 1_048_576) === null) next.storageGib = '存储为 0–1048576 的整数 GiB。'
    if (boundedCount(gpu, 64) === null) next.gpu = 'GPU 为 0–64 的整数。'
    if (boundedCount(vmCount, 1024) === null) next.vmCount = 'VM 数量为 0–1024 的整数。'
    // The backend requires a quantity only for a quota request.
    if (form.kind === 'quota' && !next.cpu && !next.memory && !next.storageGib && !next.gpu && !next.vmCount
      && !cpu && !memory && storage === '0' && gpu === '0' && vmCount === '0') {
      next.cpu = '配额申请至少填写一项数量。'
    }
    if (Object.keys(next).length === 0) {
      if (cpu) requested.cpu = cpu
      if (memory) requested.memory = memory
      requested.storageGib = Number(storage)
      requested.gpu = gpu
      requested.vmCount = Number(vmCount)
    }
  }
  if (Object.keys(next).length > 0 || days === null) return { errors: next }
  return {
    body: {
      kind: form.kind,
      target: form.target,
      targetId: form.targetId,
      requested,
      durationSeconds: days * 86400,
      reason: form.reason.trim(),
    },
  }
}

function resetForm() {
  Object.assign(form, emptyForm())
  errors.value = {}
}

async function load() {
  loadingRequests.value = true
  requests.value = { kind: 'loading', message: '加载申请…' }
  try {
    // The contract types only `cursor` and `limit`; the backend reads `mine` and `toApprove`
    // from the query string, so the selector is sent as an extra query parameter.
    const result = await listResourceRequests({ query: { limit: 100, ...(MINE_QUERY as Record<string, string>) } })
    if (result.error) {
      requests.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'RESOURCE_REQUESTS_LOAD_FAILED', '加载申请失败。') }
      return
    }
    requests.value = result.data.items.length ? { kind: 'success', data: result.data.items } : { kind: 'empty' }
  } finally {
    loadingRequests.value = false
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
    const result = await createResourceRequest({ headers: { 'Idempotency-Key': idempotencyKey() }, body: checked.body })
    if (result.error) {
      outcome.value = { kind: 'error', diagnostic: adminFailure(result.error, 'RESOURCE_REQUEST_CREATE_FAILED', '提交申请失败。').diagnostic }
      return
    }
    outcome.value = { kind: 'success', diagnostic: makeDiagnostic('RESOURCE_REQUEST_CREATED', '申请已提交，等待审批。') }
    resetForm()
    await load()
  } finally {
    submitting.value = false
  }
}

async function cancel(request: ResourceRequest) {
  cancelling.value = request.id
  outcome.value = null
  try {
    const result = await cancelResourceRequest({ path: { id: request.id }, headers: { 'Idempotency-Key': idempotencyKey() } })
    if (result.error) {
      outcome.value = { kind: 'error', diagnostic: adminFailure(result.error, 'RESOURCE_REQUEST_CANCEL_FAILED', '取消申请失败。').diagnostic }
      return
    }
    outcome.value = { kind: 'success', diagnostic: makeDiagnostic('RESOURCE_REQUEST_CANCELLED', '申请已取消。') }
    await load()
  } finally {
    cancelling.value = null
  }
}

onMounted(load)
</script>

<style scoped>
.request-list-header {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: var(--space-3);
}
</style>
