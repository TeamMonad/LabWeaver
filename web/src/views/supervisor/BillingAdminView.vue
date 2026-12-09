<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>计费</h1>
      <p>费率按“计量项 + 资源类别”发布，只对生效时刻之后的使用量生效，历史用量不会被重新计价。Credits 记在项目账户上：发放增加余额，转移把余额从一个项目挪到另一个，冲正撤销一条已经入账的流水。计费关闭时新建和重启都不扣 Credits。</p>
    </header>

    <DiagnosticBanner v-if="outcome" :diagnostic="outcome.diagnostic" :severity="outcome.kind === 'success' ? 'info' : 'error'" />

    <div class="lw-tabs" role="tablist" aria-label="计费设置">
      <button
        v-for="(label, tab) in TABS"
        :key="tab"
        type="button"
        role="tab"
        class="lw-tab"
        :class="{ active: activeTab === tab }"
        :aria-selected="activeTab === tab"
        :data-testid="`billing-tab-${tab}`"
        @click="activeTab = tab"
      >{{ label }}</button>
    </div>

    <section v-if="activeTab === 'settings'" class="md-card lw-card" aria-labelledby="billing-settings-title">
      <h2 id="billing-settings-title">计费开关</h2>
      <AsyncStateView :state="settings" empty-text="没有计费设置。" @retry="loadSettings">
        <template #success="{ data }">
          <p class="lw-hint" data-testid="billing-state">
            当前状态：{{ data.billingEnabled ? '已开启' : '未开启' }} · 版本 {{ data.version }} · 生效于 {{ formatTimestamp(data.effectiveFrom) }}
          </p>
          <ul class="billing-checklist">
            <li v-for="check in checklist" :key="check.key" :data-testid="`billing-check-${check.key}`">
              <GcpStatusPill :state="check.ok ? 'ready' : 'failed'" :label="check.ok ? '已满足' : '未满足'" size="sm" />
              <span>{{ check.label }}</span>
              <span class="lw-hint">{{ check.detail }}</span>
            </li>
          </ul>
          <form class="lw-form" novalidate @submit.prevent="saveSettings(data)">
            <label class="lw-field">
              <span class="lw-field-label">生效时间</span>
              <AppDateTimePicker v-model="effectiveFrom" aria-label="生效时间" data-testid="billing-effective-from" />
              <span v-if="settingsError" class="lw-form-error" data-testid="billing-settings-error">{{ settingsError }}</span>
            </label>
            <div class="lw-actions">
              <button type="submit" class="filled-button" :disabled="savingSettings" data-testid="billing-save">
                {{ data.billingEnabled ? '保存（关闭计费）' : '开启计费' }}
              </button>
              <button type="button" class="text-button" :disabled="savingSettings" @click="loadAll">刷新</button>
            </div>
          </form>
        </template>
      </AsyncStateView>
    </section>

    <section v-else-if="activeTab === 'rates'" class="md-card lw-card" aria-labelledby="billing-rates-title">
      <h2 id="billing-rates-title">费率</h2>
      <form class="lw-form" novalidate @submit.prevent="submitRate">
        <div class="lw-form-row">
          <label class="lw-field">
            <span class="lw-field-label">计量项</span>
            <AppSelect v-model="rateForm.meter" aria-label="计量项" data-testid="rate-meter">
              <option v-for="meter in METERS" :key="meter" :value="meter">{{ meter }}</option>
            </AppSelect>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">资源类别</span>
            <input v-model.trim="rateForm.resourceClass" class="text-input lw-mono" :list="'billing-rate-classes'" data-testid="rate-class" />
            <datalist id="billing-rate-classes">
              <option v-for="value in RESOURCE_CLASSES" :key="value" :value="value" />
            </datalist>
            <span v-if="rateErrors.resourceClass" class="lw-form-error">{{ rateErrors.resourceClass }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">每单位 Credits</span>
            <input v-model.trim="rateForm.creditsPerUnit" class="text-input lw-mono" inputmode="decimal" placeholder="例如 0.500000" data-testid="rate-credits" />
            <span v-if="rateErrors.creditsPerUnit" class="lw-form-error">{{ rateErrors.creditsPerUnit }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">生效时间</span>
            <AppDateTimePicker v-model="rateForm.effectiveFrom" aria-label="费率生效时间" data-testid="rate-effective-from" />
            <span v-if="rateErrors.effectiveFrom" class="lw-form-error">{{ rateErrors.effectiveFrom }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">失效时间（可选）</span>
            <AppDateTimePicker v-model="rateForm.effectiveUntil" aria-label="费率失效时间" data-testid="rate-effective-until" />
            <span v-if="rateErrors.effectiveUntil" class="lw-form-error">{{ rateErrors.effectiveUntil }}</span>
          </label>
        </div>
        <p class="lw-hint">单位与计量项相同。GPU 费的资源类别写成 <code class="lw-mono">gpu:模式:型号</code>，例如 <code class="lw-mono">gpu:exclusive:V100</code>。同一计量项和类别不能发布两个从同一时刻起生效的费率。</p>
        <div class="lw-actions">
          <button type="submit" class="filled-button" :disabled="savingRate" data-testid="rate-publish">发布费率</button>
        </div>
      </form>
      <AsyncStateView :state="rates" empty-text="还没有费率。" @retry="loadRates">
        <template #success="{ data }">
          <DataTable :columns="rateColumns" :rows="data" aria-label="费率">
            <template #meter="{ row }"><code class="lw-mono">{{ row.meter }}</code></template>
            <template #resourceClass="{ row }"><code class="lw-mono">{{ row.resourceClass }}</code></template>
            <template #creditsPerUnit="{ row }">{{ row.creditsPerUnit }}</template>
            <template #unit="{ row }">{{ row.unit }}</template>
            <template #effectiveFrom="{ row }">{{ formatTimestamp(row.effectiveFrom) }}</template>
            <template #effectiveUntil="{ row }">{{ row.effectiveUntil ? formatTimestamp(row.effectiveUntil) : '长期有效' }}</template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>

    <section v-else-if="activeTab === 'operations'" class="md-card lw-card" aria-labelledby="billing-operations-title">
      <h2 id="billing-operations-title">Credits 操作</h2>
      <form class="lw-form" novalidate @submit.prevent="runOperation">
        <div class="lw-form-row">
          <label class="lw-field">
            <span class="lw-field-label">操作</span>
            <AppSelect v-model="operationForm.kind" aria-label="操作类型" data-testid="operation-kind">
              <option value="grant">发放</option>
              <option value="transfer">转移</option>
              <option value="adjust">调整</option>
              <option value="reverse">冲正</option>
            </AppSelect>
          </label>
          <label v-if="operationForm.kind !== 'reverse'" class="lw-field lw-field--wide">
            <span class="lw-field-label">{{ operationForm.kind === 'transfer' ? '转出项目 ID' : '项目 ID' }}</span>
            <input v-model.trim="operationForm.projectId" class="text-input lw-mono" data-testid="operation-project" />
          </label>
          <label v-if="operationForm.kind === 'transfer'" class="lw-field lw-field--wide">
            <span class="lw-field-label">转入项目 ID</span>
            <input v-model.trim="operationForm.destinationProjectId" class="text-input lw-mono" data-testid="operation-destination" />
          </label>
          <label v-if="operationForm.kind === 'reverse'" class="lw-field lw-field--wide">
            <span class="lw-field-label">要冲正的流水 ID</span>
            <input v-model.trim="operationForm.entryId" class="text-input lw-mono" data-testid="operation-entry" />
          </label>
          <label v-if="operationForm.kind !== 'reverse'" class="lw-field">
            <span class="lw-field-label">数量</span>
            <input v-model.trim="operationForm.amount" class="text-input lw-mono" inputmode="decimal" data-testid="operation-amount" />
          </label>
        </div>
        <label class="lw-field">
          <span class="lw-field-label">原因</span>
          <textarea v-model="operationForm.reason" class="text-input" rows="2" maxlength="2000" data-testid="operation-reason" />
        </label>
        <p class="lw-hint" data-testid="operation-error" role="alert">{{ operationError }}</p>
        <p class="lw-hint">调整可以为负数（扣减余额）；转移不能超过转出账户的余额；冲正按流水 ID 撤销那次入账。</p>
        <div class="lw-actions">
          <button type="submit" class="filled-button" :disabled="runningOperation" data-testid="operation-submit">提交操作</button>
        </div>
      </form>
      <h3>流水</h3>
      <AsyncStateView :state="operations" empty-text="还没有 Credits 流水。" @retry="loadOperations">
        <template #success="{ data }">
          <DataTable :columns="operationColumns" :rows="data" aria-label="Credits 流水">
            <template #createdAt="{ row }">{{ formatTimestamp(String(row.createdAt)) }}</template>
            <template #kind="{ row }">{{ OPERATION_KIND_LABEL[String(row.kind)] ?? String(row.kind) }}</template>
            <template #projectId="{ row }"><code class="lw-mono">{{ shortId(String(row.projectId)) }}</code></template>
            <template #amount="{ row }">{{ String(row.amount ?? '—') }}</template>
            <template #reason="{ row }">{{ String(row.reason ?? '—') }}</template>
            <template #id="{ row }"><code class="lw-mono">{{ shortId(String(row.id)) }}</code></template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>

    <section v-else class="md-card lw-card" aria-labelledby="billing-batch-title">
      <h2 id="billing-batch-title">批量发放</h2>
      <p class="lw-hint">每行：<code class="lw-mono">项目ID,数量,原因</code>。同一批次标识重复提交时每一行只会入账一次；生成批次标识后请不要修改内容。</p>
      <div class="lw-form">
        <div class="lw-form-row">
          <label class="lw-field lw-field--wide">
            <span class="lw-field-label">批次标识</span>
            <input v-model.trim="batchId" class="text-input lw-mono" data-testid="batch-id" />
          </label>
          <button type="button" class="tonal-button small" @click="batchId = idempotencyKey()">重新生成</button>
        </div>
        <CsvTextInput v-model="batchText" label="批量发放内容" hint="第一行以 projectId 开头时作为表头跳过。" placeholder="0198f3a4-0000-7000-8000-000000000001,100,2026 秋季学期拨款" testid="batch-text" />
        <p class="lw-form-error" role="alert" data-testid="batch-error">{{ batchError }}</p>
        <div class="lw-actions">
          <button type="button" class="filled-button" :disabled="runningBatch" data-testid="batch-submit" @click="runBatch">提交批次</button>
        </div>
      </div>
      <DataTable v-if="batchRows.length" :columns="batchColumns" :rows="batchRows" aria-label="批量发放结果">
        <template #row="{ row }">{{ row.row + 1 }}</template>
        <template #projectId="{ row }"><code class="lw-mono">{{ shortId(row.projectId) }}</code></template>
        <template #status="{ row }">
          <GcpStatusPill :state="row.status === 'granted' ? 'ready' : 'failed'" :label="row.status === 'granted' ? '已入账' : '失败'" size="sm" />
        </template>
        <template #diagnosticCode="{ row }">{{ row.diagnosticCode ?? '—' }}</template>
      </DataTable>
    </section>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, reactive, ref } from 'vue'
import {
  batchCredits,
  createCreditOperation,
  getBillingSettings,
  getProjectCreditAccount,
  listCreditOperations,
  listPools,
  listRates,
  publishRate,
  putBillingSettings,
} from '@labweaver/client-sdk'
import type { BillingSettings, CreditsBatchRow, CreditsBatchRowResult, CreditOperationKind, RateVersion } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import AppDateTimePicker from '@/components/form/AppDateTimePicker.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import CsvTextInput from '@/components/supervisor/CsvTextInput.vue'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'

const TABS = { settings: '计费开关', rates: '费率', operations: 'Credits 操作', batch: '批量发放' } as const
type Tab = keyof typeof TABS

const METERS = ['vcpu_hour', 'gib_memory_hour', 'gib_storage_hour', 'gpu_hour'] as const
const RESOURCE_CLASSES = ['container', 'vm', 'task', 'volume'] as const
const OPERATION_KIND_LABEL: Record<string, string> = { grant: '发放', transfer: '转移', adjust: '调整', reverse: '冲正' }
/** Meter and resource class pairs that must have an effective rate before billing can be enabled. */
const REQUIRED_RATES: readonly { meter: string; resourceClass: string }[] = [
  { meter: 'vcpu_hour', resourceClass: 'container' },
  { meter: 'gib_memory_hour', resourceClass: 'container' },
  { meter: 'gib_storage_hour', resourceClass: 'volume' },
  { meter: 'vcpu_hour', resourceClass: 'vm' },
  { meter: 'gib_memory_hour', resourceClass: 'vm' },
  { meter: 'vcpu_hour', resourceClass: 'task' },
  { meter: 'gib_memory_hour', resourceClass: 'task' },
]
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i
const DECIMAL = /^-?\d+(\.\d{1,6})?$/

const activeTab = ref<Tab>('settings')
const outcome = ref<{ kind: 'success' | 'error'; diagnostic: DiagnosticViewModel } | null>(null)

const settings = ref<AsyncState<BillingSettings>>({ kind: 'idle' })
const rates = ref<AsyncState<RateVersion[]>>({ kind: 'idle' })
const operations = ref<AsyncState<Record<string, unknown>[]>>({ kind: 'idle' })
const effectiveFrom = ref('')
const settingsError = ref('')
const savingSettings = ref(false)

const rateForm = reactive({ meter: 'vcpu_hour', resourceClass: 'container', creditsPerUnit: '', effectiveFrom: localInput(new Date()), effectiveUntil: '' })
const rateErrors = ref<Partial<Record<'resourceClass' | 'creditsPerUnit' | 'effectiveFrom' | 'effectiveUntil', string>>>({})
const savingRate = ref(false)

const operationForm = reactive<{ kind: CreditOperationKind; projectId: string; destinationProjectId: string; entryId: string; amount: string; reason: string }>({
  kind: 'grant',
  projectId: '',
  destinationProjectId: '',
  entryId: '',
  amount: '',
  reason: '',
})
const operationError = ref('')
const runningOperation = ref(false)

const batchId = ref(idempotencyKey())
const batchText = ref('')
const batchError = ref('')
const runningBatch = ref(false)
const batchRows = ref<CreditsBatchRowResult[]>([])

const rateColumns: DataTableColumn[] = [
  { key: 'meter', title: '计量项' },
  { key: 'resourceClass', title: '资源类别' },
  { key: 'creditsPerUnit', title: '每单位 Credits', align: 'end' },
  { key: 'unit', title: '单位' },
  { key: 'effectiveFrom', title: '生效时间' },
  { key: 'effectiveUntil', title: '失效时间' },
]
const operationColumns: DataTableColumn[] = [
  { key: 'createdAt', title: '时间' },
  { key: 'kind', title: '类型' },
  { key: 'projectId', title: '项目' },
  { key: 'amount', title: '数量', align: 'end' },
  { key: 'reason', title: '原因', truncate: true },
  { key: 'id', title: '流水 ID' },
]
const batchColumns: DataTableColumn[] = [
  { key: 'row', title: '行', align: 'end' },
  { key: 'projectId', title: '项目' },
  { key: 'status', title: '结果' },
  { key: 'diagnosticCode', title: '诊断码' },
]

function instant(value: string): string | null {
  if (!value) return null
  const parsed = new Date(value)
  return Number.isNaN(parsed.getTime()) ? null : parsed.toISOString()
}

function localInput(date: Date): string {
  const pad = (value: number) => String(value).padStart(2, '0')
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`
}

/** Rates that are already effective at `at`, keyed by meter and class. */
function effectiveRates(at: string): Set<string> {
  const found = new Set<string>()
  if (rates.value.kind !== 'success') return found
  const moment = new Date(at).getTime()
  if (Number.isNaN(moment)) return found
  for (const rate of rates.value.data) {
    const from = new Date(rate.effectiveFrom).getTime()
    const until = rate.effectiveUntil ? new Date(rate.effectiveUntil).getTime() : Number.POSITIVE_INFINITY
    if (from <= moment && moment < until) found.add(`${rate.meter}:${rate.resourceClass}`)
  }
  return found
}

const checklist = computed(() => {
  const at = instant(effectiveFrom.value) ?? new Date().toISOString()
  const covered = effectiveRates(at)
  const missing = REQUIRED_RATES.filter((pair) => !covered.has(`${pair.meter}:${pair.resourceClass}`))
  const rootPoolConfigured = poolsConfigured.value
  return [
    {
      key: 'root_pool',
      ok: rootPoolConfigured,
      label: '平台根池已配置',
      detail: rootPoolConfigured ? '平台根池已有非零上限。' : '请先在“资源池”页给平台根池设置上限。',
    },
    {
      key: 'rates',
      ok: missing.length === 0,
      label: '费率已确认',
      detail: missing.length === 0
        ? '生效时刻起每个计量项和资源类别都有费率。'
        : `缺少 ${missing.map((pair) => `${pair.meter} / ${pair.resourceClass}`).join('、')}。`,
    },
    {
      key: 'funded',
      ok: fundedAccounts.value > 0,
      label: '至少一个账户有 Credits',
      detail: fundedAccounts.value > 0 ? `已有 ${fundedAccounts.value} 个组织账户有余额。` : '请先在“Credits 操作”或“批量发放”中给账户发放 Credits。',
    },
    {
      key: 'bindings',
      ok: boundPools.value > 0,
      label: '课程付款绑定',
      detail: boundPools.value > 0 ? `已有 ${boundPools.value} 个资源池绑定 Credits 账户项目。` : '请先在“资源池”页确认组织池绑定的 Credits 账户。',
    },
  ]
})

const poolsConfigured = ref(false)
const fundedAccounts = ref(0)
const boundPools = ref(0)

async function loadSettings() {
  settings.value = { kind: 'loading', message: '加载计费设置…' }
  const result = await getBillingSettings()
  if (result.error) {
    settings.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'BILLING_SETTINGS_LOAD_FAILED', '加载计费设置失败。') }
    return
  }
  settings.value = { kind: 'success', data: result.data }
  effectiveFrom.value = localInput(new Date())
}

async function loadRates() {
  rates.value = { kind: 'loading', message: '加载费率…' }
  const result = await listRates({ query: { limit: 200 } })
  if (result.error) {
    rates.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'BILLING_RATES_LOAD_FAILED', '加载费率失败。') }
    return
  }
  rates.value = result.data.items.length ? { kind: 'success', data: result.data.items } : { kind: 'empty' }
}

async function loadOperations() {
  operations.value = { kind: 'loading', message: '加载流水…' }
  const result = await listCreditOperations({ query: { limit: 100 } })
  if (result.error) {
    operations.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'BILLING_OPERATIONS_LOAD_FAILED', '加载 Credits 流水失败。') }
    return
  }
  operations.value = result.data.items.length ? { kind: 'success', data: result.data.items } : { kind: 'empty' }
}

async function loadReadiness() {
  const result = await listPools({ query: { limit: 200 } })
  if (result.error) {
    poolsConfigured.value = false
    boundPools.value = 0
    fundedAccounts.value = 0
    return
  }
  const pools = result.data.items
  const root = pools.find((pool) => pool.kind === 'platform')
  poolsConfigured.value = Boolean(root && (root.cpu !== '0' || root.memory !== '0' || root.storageGib > 0 || root.gpu !== '0' || root.vmCount > 0))
  const bound = pools.filter((pool) => pool.creditsAccountProjectId)
  boundPools.value = bound.length
  const balances = await Promise.all(bound.map(async (pool) => {
    const account = await getProjectCreditAccount({ path: { projectId: pool.creditsAccountProjectId as string } })
    return !account.error && Number(account.data.balance) > 0
  }))
  fundedAccounts.value = balances.filter(Boolean).length
}

async function loadAll() {
  outcome.value = null
  await Promise.all([loadSettings(), loadRates(), loadOperations(), loadReadiness()])
}

async function saveSettings(current: BillingSettings) {
  const at = instant(effectiveFrom.value)
  if (!at) {
    settingsError.value = '请选择生效时间。'
    return
  }
  settingsError.value = ''
  savingSettings.value = true
  outcome.value = null
  try {
    const result = await putBillingSettings({
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { version: current.version + 1, billingEnabled: !current.billingEnabled, effectiveFrom: at },
    })
    if (result.error) {
      outcome.value = { kind: 'error', diagnostic: adminFailure(result.error, 'BILLING_SETTINGS_SAVE_FAILED', '保存计费设置失败。').diagnostic }
      return
    }
    outcome.value = { kind: 'success', diagnostic: makeDiagnostic('BILLING_SETTINGS_SAVED', result.data.billingEnabled ? '计费已开启。' : '计费已关闭。') }
    await loadAll()
  } finally {
    savingSettings.value = false
  }
}

async function submitRate() {
  const next: typeof rateErrors.value = {}
  if (!rateForm.resourceClass.trim()) next.resourceClass = '请填写资源类别。'
  if (!DECIMAL.test(rateForm.creditsPerUnit.trim()) || rateForm.creditsPerUnit.trim().startsWith('-')) next.creditsPerUnit = '每单位 Credits 为非负数，最多 6 位小数。'
  const from = instant(rateForm.effectiveFrom)
  if (!from) next.effectiveFrom = '请选择生效时间。'
  const until = instant(rateForm.effectiveUntil)
  if (rateForm.effectiveUntil && !until) next.effectiveUntil = '失效时间无效。'
  if (from && until && new Date(until).getTime() <= new Date(from).getTime()) next.effectiveUntil = '失效时间必须晚于生效时间。'
  if (Object.keys(next).length > 0 || !from) {
    rateErrors.value = next
    return
  }
  rateErrors.value = {}
  savingRate.value = true
  outcome.value = null
  try {
    const result = await publishRate({
      headers: { 'Idempotency-Key': idempotencyKey() } as Record<string, string>,
      body: {
        meter: rateForm.meter,
        resourceClass: rateForm.resourceClass.trim(),
        creditsPerUnit: rateForm.creditsPerUnit.trim(),
        unit: rateForm.meter,
        effectiveFrom: from,
        ...(until ? { effectiveUntil: until } : {}),
      },
    })
    if (result.error) {
      outcome.value = { kind: 'error', diagnostic: adminFailure(result.error, 'BILLING_RATE_PUBLISH_FAILED', '发布费率失败。').diagnostic }
      return
    }
    outcome.value = { kind: 'success', diagnostic: makeDiagnostic('BILLING_RATE_PUBLISHED', `费率 ${result.data.meter} / ${result.data.resourceClass} 已发布。`) }
    rateForm.creditsPerUnit = ''
    await loadRates()
  } finally {
    savingRate.value = false
  }
}

async function runOperation() {
  const form = operationForm
  operationError.value = ''
  const reason = form.reason.trim()
  if (!reason) {
    operationError.value = '请填写原因。'
    return
  }
  const body: { kind: CreditOperationKind; reason: string; projectId?: string; destinationProjectId?: string; entryId?: string; amount?: string } = { kind: form.kind, reason }
  if (form.kind === 'reverse') {
    if (!UUID.test(form.entryId)) {
      operationError.value = '请填写要冲正的流水完整 UUID。'
      return
    }
    body.entryId = form.entryId
  } else {
    if (!UUID.test(form.projectId)) {
      operationError.value = '请填写项目完整 UUID。'
      return
    }
    body.projectId = form.projectId
    if (form.kind === 'transfer') {
      if (!UUID.test(form.destinationProjectId)) {
        operationError.value = '请填写转入项目完整 UUID。'
        return
      }
      body.destinationProjectId = form.destinationProjectId
    }
    const amount = form.amount.trim()
    if (!DECIMAL.test(amount) || (form.kind !== 'adjust' && amount.startsWith('-'))) {
      operationError.value = form.kind === 'adjust' ? '数量为最多 6 位小数的数字，调整可以为负。' : '数量为非负数，最多 6 位小数。'
      return
    }
    body.amount = amount
  }
  runningOperation.value = true
  outcome.value = null
  try {
    const result = await createCreditOperation({ headers: { 'Idempotency-Key': idempotencyKey() }, body })
    if (result.error) {
      outcome.value = { kind: 'error', diagnostic: adminFailure(result.error, 'BILLING_OPERATION_FAILED', 'Credits 操作失败。').diagnostic }
      return
    }
    outcome.value = { kind: 'success', diagnostic: makeDiagnostic('BILLING_OPERATION_DONE', `${OPERATION_KIND_LABEL[form.kind]}已提交。`) }
    form.amount = ''
    await Promise.all([loadOperations(), loadReadiness()])
  } finally {
    runningOperation.value = false
  }
}

function parseBatch(text: string): { rows: CreditsBatchRow[] } | { error: string } {
  const rows: CreditsBatchRow[] = []
  const lines = text.split(/\r?\n/).map((line) => line.trim()).filter(Boolean)
  lines.forEach((line, index) => {
    if (index === 0 && /^projectid$/i.test(line.split(',')[0].trim())) return
    const cells = line.split(',').map((cell) => cell.trim())
    if (cells.length < 2) {
      batchError.value = `第 ${index + 1} 行不是「项目ID,数量,原因」。`
      return
    }
    const [projectId, amount, ...rest] = cells
    if (!UUID.test(projectId)) {
      batchError.value = `第 ${index + 1} 行的项目 ID 不是完整的 UUID。`
      return
    }
    if (!DECIMAL.test(amount) || amount.startsWith('-')) {
      batchError.value = `第 ${index + 1} 行的数量不是非负数（最多 6 位小数）。`
      return
    }
    const reason = rest.join(',')
    if (!reason) {
      batchError.value = `第 ${index + 1} 行缺少原因。`
      return
    }
    rows.push({ projectId, amount, reason })
  })
  if (batchError.value) return { error: batchError.value }
  if (rows.length === 0) return { error: '没有可提交的行。' }
  if (rows.length > 2000) return { error: '一个批次最多 2000 行。' }
  return { rows }
}

async function runBatch() {
  batchError.value = ''
  batchRows.value = []
  if (!batchId.value.trim()) {
    batchError.value = '请填写批次标识。'
    return
  }
  const parsed = parseBatch(batchText.value)
  if ('error' in parsed) {
    batchError.value = parsed.error
    return
  }
  runningBatch.value = true
  outcome.value = null
  try {
    const result = await batchCredits({ headers: { 'Idempotency-Key': idempotencyKey() }, body: { batchId: batchId.value.trim(), rows: parsed.rows } })
    if (result.error) {
      outcome.value = { kind: 'error', diagnostic: adminFailure(result.error, 'BILLING_BATCH_FAILED', '批量发放失败。').diagnostic }
      return
    }
    batchRows.value = result.data.rows
    const failed = result.data.rows.filter((row) => row.status !== 'granted').length
    outcome.value = {
      kind: failed > 0 ? 'error' : 'success',
      diagnostic: makeDiagnostic('BILLING_BATCH_DONE', failed > 0 ? `共 ${result.data.rows.length} 行，${failed} 行没有入账。` : `共 ${result.data.rows.length} 行，全部入账。`),
    }
    await Promise.all([loadOperations(), loadReadiness()])
  } finally {
    runningBatch.value = false
  }
}

onMounted(loadAll)
</script>

<style scoped>
.billing-checklist {
  display: grid;
  gap: var(--space-2);
  list-style: none;
}
.billing-checklist li {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}
</style>
