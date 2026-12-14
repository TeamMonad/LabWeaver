<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>计费</h1>
      <p>计费按资源分配量和实际计量时长结算，不是按启动次数收费。关闭期间不计费，但此前的用量可能稍后入账。页面时间使用浏览器时区（{{ timeZone }}）。</p>
    </header>

    <DiagnosticBanner v-if="outcome" :diagnostic="outcome.diagnostic" :severity="outcome.kind === 'success' ? 'info' : 'error'" :retryable="false" />
    <ConfirmDialog
      :open="!!pending"
      :title="pending?.title ?? ''"
      :description="pending?.description ?? ''"
      :confirm-text="pending?.action ?? '确认'"
      severity="warning"
      @cancel="pending = null"
      @confirm="confirmChange"
    />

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
          <p class="lw-hint">下列是开启前的预检，不代表已通过全部审核。平台还会检查启用中的课程付款绑定、活动 GPU 费率以及相关服务是否可用。关闭计费不受预检限制。</p>
          <DiagnosticBanner v-if="readinessError" :diagnostic="readinessError" :retryable="true" @retry="loadReadiness" />
          <DiagnosticBanner v-if="rates.kind === 'error'" :diagnostic="rates.diagnostic" :retryable="true" @retry="loadRates" />
          <ul class="billing-checklist">
            <li v-for="check in checklist" :key="check.key" :data-testid="`billing-check-${check.key}`">
              <GcpStatusPill :state="check.ok == null ? 'unknown' : check.ok ? 'ready' : 'failed'" :label="check.ok == null ? '未确认' : check.ok ? '已满足' : '未满足'" size="sm" />
              <span>{{ check.label }}</span>
              <span class="lw-hint">{{ check.detail }}</span>
            </li>
          </ul>
          <p class="lw-hint">计费开启时，新建或重启要核对实际付款账户和费率。余额不大于零时拒绝新增或重启；已运行资源继续结算，可能产生欠费。</p>
          <form class="lw-form" aria-labelledby="billing-settings-title" novalidate @submit.prevent="saveSettings(data)">
            <label class="lw-field">
              <span class="lw-field-label">生效时间</span>
              <span id="billing-effective-hint" class="lw-hint">开关最早在服务端受理时生效，不追溯到所选分钟的起点。未来时间表示预约；当前状态只显示已生效版本。</span>
              <AppDateTimePicker v-model="effectiveFrom" required :disabled="savingSettings" aria-label="生效时间" :aria-describedby="settingsError ? 'billing-effective-hint billing-error' : 'billing-effective-hint'" data-testid="billing-effective-from" @update:model-value="settingsError = ''" />
              <span v-if="settingsError" id="billing-error" class="lw-form-error" role="alert" data-testid="billing-settings-error">{{ settingsError }}</span>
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
      <p class="lw-hint">费率版本不可修改或删除。同一计量项和类别只能追加更晚生效的价格；不能改写已计量且已有价格的用量，即使尚未结算。</p>
      <p class="lw-hint">从生效时刻起计价，不含失效时刻。新版本生效即替代旧版，即使新版到期也不会恢复旧价。缺价时请核对缺口起点后补发。</p>
      <form class="lw-form" aria-labelledby="billing-rates-title" :inert="savingRate" novalidate @submit.prevent="submitRate">
        <div class="lw-form-row">
          <label class="lw-field">
            <span class="lw-field-label">计量项</span>
            <AppSelect v-model="rateForm.meter" aria-label="计量项" data-testid="rate-meter">
              <option v-for="meter in METERS" :key="meter" :value="meter">{{ meter }}</option>
            </AppSelect>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">资源类别</span>
            <input v-if="rateForm.meter === 'gpu_hour'" v-model.trim="rateForm.gpuClass" class="text-input lw-mono" placeholder="gpu:模式:型号" data-testid="rate-class" />
            <AppSelect v-else v-model="rateForm.resourceClass" aria-label="资源类别" data-testid="rate-class">
              <option v-for="value in RESOURCE_CLASSES" :key="value" :value="value">{{ value }}</option>
            </AppSelect>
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
        <p class="lw-hint">每单位价格按小时计。GPU 类别格式为 <code class="lw-mono">gpu:模式:型号</code>，须与实际计量的模式和型号完全一致。</p>
        <p class="lw-hint">通常每 30 秒及状态变化时采样，约每 2 秒轮询结算。状态未知或间隔超过 45 秒的窗口不扣费。按开关和费率边界分段，以分配量 × 毫秒数 × 单价 ÷ 3,600,000 计算，截断至 6 位小数，余数结转。</p>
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
            <template #effectiveUntil="{ row }">{{ row.effectiveUntil ? formatTimestamp(row.effectiveUntil) : '未设置（仍可被新版替代）' }}</template>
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
import { computed, onMounted, reactive, ref, shallowRef } from 'vue'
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
import type { BillingSettings, CreditsBatchRow, CreditsBatchRowResult, CreditOperationKind, PublishRateVersion, RateVersion } from '@labweaver/client-sdk'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import AppDateTimePicker from '@/components/form/AppDateTimePicker.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import CsvTextInput from '@/components/supervisor/CsvTextInput.vue'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { collectCursorPages } from '@/utils/cursorPagination'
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
const timeZone = Intl.DateTimeFormat().resolvedOptions().timeZone
const pending = shallowRef<{ title: string; description: string; action: string; submit: () => Promise<void> } | null>(null)
function confirmChange() {
  const request = pending.value
  pending.value = null
  if (request) void request.submit()
}
const outcome = ref<{ kind: 'success' | 'error'; diagnostic: DiagnosticViewModel } | null>(null)

const settings = ref<AsyncState<BillingSettings>>({ kind: 'idle' })
const rates = ref<AsyncState<RateVersion[]>>({ kind: 'idle' })
const operations = ref<AsyncState<Record<string, unknown>[]>>({ kind: 'idle' })
const effectiveFrom = ref('')
const settingsError = ref('')
const savingSettings = ref(false)

const rateForm = reactive({ meter: 'vcpu_hour', resourceClass: 'container', gpuClass: '', creditsPerUnit: '', effectiveFrom: localInput(new Date()), effectiveUntil: '' })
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
  { key: 'effectiveUntil', title: '设定失效时间' },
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

const readiness = ref<{ configured: boolean; bound: number; funded: number | null } | null>(null)
const readinessError = ref<DiagnosticViewModel | null>(null)
const checkedAt = ref(Date.now())

// Select the latest version first, then check expiration. No fallback to an older price.
function missingRates(moment: number) {
  if (rates.value.kind === 'empty') return REQUIRED_RATES
  if (rates.value.kind !== 'success') return null
  const latest = new Map<string, RateVersion>()
  for (const rate of rates.value.data) {
    const from = Date.parse(rate.effectiveFrom)
    if (from > moment) continue
    const key = `${rate.meter}:${rate.resourceClass}`
    const previous = latest.get(key)
    if (!previous || Date.parse(previous.effectiveFrom) < from) latest.set(key, rate)
  }
  return REQUIRED_RATES.filter(({ meter, resourceClass }) => {
    const rate = latest.get(`${meter}:${resourceClass}`)
    return !rate || (!!rate.effectiveUntil && Date.parse(rate.effectiveUntil) <= moment)
  })
}
const checklist = computed(() => {
  const at = instant(effectiveFrom.value)
  const missing = at ? missingRates(Math.max(checkedAt.value, Date.parse(at))) : null
  const state = readiness.value
  return [
    {
      key: 'root_pool', ok: state?.configured, label: '平台根池已配置',
      detail: !state ? '请确认资源池读取结果。' : state.configured ? '平台根池已有非零上限。' : '请在“资源池”设置平台根池上限。',
    },
    {
      key: 'rates', ok: missing ? missing.length === 0 : null, label: '七项基础费率',
      detail: !missing ? '请确认生效时间和费率读取结果。' : missing.length
        ? `生效时缺少 ${missing.map((pair) => `${pair.meter} / ${pair.resourceClass}`).join('、')}。`
        : '预检时均有有效版本，不含 GPU。',
    },
    {
      key: 'bindings', ok: state && state.bound > 0, label: '资源池已绑定账户',
      detail: !state ? '请确认资源池读取结果。' : state.bound ? `${state.bound} 个池已有绑定；课程付款一致性由服务端核对。` : '请先在“资源池”绑定账户项目。',
    },
    {
      key: 'funded', ok: state?.funded == null ? null : state.funded > 0, label: '至少一个池已绑定正余额账户',
      detail: state?.funded == null ? '未能确认账户余额。' : state.funded ? '已有绑定账户余额为正。' : '请在“Credits 操作”中给已绑定的项目发放 Credits。',
    },
  ]
})

async function loadSettings() {
  settings.value = { kind: 'loading', message: '加载计费设置…' }
  const result = await getBillingSettings()
  if (result.error) {
    settings.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'BILLING_SETTINGS_LOAD_FAILED', '加载计费设置失败。') }
    return
  }
  settings.value = { kind: 'success', data: result.data }
  effectiveFrom.value = localInput(new Date())
  checkedAt.value = Date.now()
  settingsError.value = ''
}

async function loadRates() {
  rates.value = { kind: 'loading', message: '加载费率…' }
  try {
    const page = await collectCursorPages((cursor) => listRates({ query: { limit: 200, ...(cursor ? { cursor } : {}) } }))
    rates.value = page.items.length ? { kind: 'success', data: page.items } : { kind: 'empty' }
    checkedAt.value = Date.now()
  } catch (error) {
    rates.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'BILLING_RATES_LOAD_FAILED', '加载费率失败。') }
  }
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
  readiness.value = null
  readinessError.value = null
  try {
    const page = await collectCursorPages((cursor) => listPools({ query: { limit: 200, ...(cursor ? { cursor } : {}) } }))
    const root = page.items.find((pool) => pool.kind === 'platform')
    const configured = Boolean(root && (root.cpu !== '0' || root.memory !== '0' || root.storageGib > 0 || root.gpu !== '0' || root.vmCount > 0))
    const ids = new Set<string>()
    let bound = 0
    for (const pool of page.items) {
      if (pool.creditsAccountProjectId) {
        bound++
        ids.add(pool.creditsAccountProjectId)
      }
    }
    const accounts = await Promise.all(Array.from(ids, (projectId) => getProjectCreditAccount({ path: { projectId } })))
    const funded = accounts.filter((account) => account.data && Number(account.data.balance) > 0).length
    const failure = accounts.find((account) => account.error)?.error
    if (failure) readinessError.value = diagnosticFromError(failure, 'BILLING_BALANCE_FAILED', '未能读取部分绑定账户的余额。')
    readiness.value = { configured, bound, funded: failure && !funded ? null : funded }
  } catch (error) {
    readinessError.value = diagnosticFromError(error, 'BILLING_READINESS_FAILED', '无法核对资源池和账户，重试后再开启计费。')
  }
}

async function loadAll() {
  outcome.value = null
  await Promise.all([loadSettings(), loadRates(), loadOperations(), loadReadiness()])
}

function saveSettings(current: BillingSettings) {
  if (savingSettings.value || pending.value) return
  const at = instant(effectiveFrom.value)
  if (!at) {
    settingsError.value = '请选择生效时间。'
    return
  }
  checkedAt.value = Date.now()
  const enabling = !current.billingEnabled
  if (enabling && checklist.value.some((item) => !item.ok)) {
    settingsError.value = '请先完成上方预检，修改后刷新确认。'
    return
  }
  settingsError.value = ''
  const action = enabling ? '开启计费' : '关闭计费'
  pending.value = {
    title: `确认${action}？`,
    action: `确认${action}`,
    description: `计划于 ${formatTimestamp(at)}（${timeZone}）${action}，最早在提交时生效。${enabling ? '将按实际计量扣除付款项目的 Credits，运行中可能欠费。' : '生效后新产生的用量不扣费，既往用量仍可能入账。'}已入账费用不会因再次切换开关而撤销。`,
    submit: () => publishSettings({ version: current.version + 1, billingEnabled: enabling, effectiveFrom: at }),
  }
}

async function publishSettings(body: BillingSettings) {
  savingSettings.value = true
  outcome.value = null
  try {
    const result = await putBillingSettings({ headers: { 'Idempotency-Key': idempotencyKey() }, body })
    if (result.error) throw result.error
    const setting = result.data
    const action = setting.billingEnabled ? '开启' : '关闭'
    outcome.value = { kind: 'success', diagnostic: makeDiagnostic('BILLING_SETTINGS_SAVED', `计费设置版本 ${setting.version} 已保存：${formatTimestamp(setting.effectiveFrom)} 生效（${action}）。`) }
    await loadSettings()
  } catch (error) {
    const diagnostic = diagnosticFromError(error, 'BILLING_SETTINGS_SAVE_FAILED', '无法确认计费设置是否已保存，请刷新核对。')
    if (diagnostic.status === 409) diagnostic.nextStep = '请核对上方预检、课程付款绑定和活动 GPU 费率。若版本冲突，请刷新并检查是否已有尚未生效的预约，不要重复提交。'
    outcome.value = { kind: 'error', diagnostic }
  } finally {
    savingSettings.value = false
  }
}

function submitRate() {
  if (savingRate.value || pending.value) return
  const next: typeof rateErrors.value = {}
  const resourceClass = rateForm.meter === 'gpu_hour' ? rateForm.gpuClass : rateForm.resourceClass
  if (rateForm.meter === 'gpu_hour' && !/^gpu:(exclusive|mig|time_slice|vm_passthrough|vm_vgpu):[^:]+$/.test(resourceClass)) {
    next.resourceClass = '请使用 gpu:模式:型号。模式可选 exclusive、mig、time_slice、vm_passthrough、vm_vgpu。'
  }
  if (!/^\d{1,32}(\.\d{1,6})?$/.test(rateForm.creditsPerUnit)) next.creditsPerUnit = '每单位 Credits 为非负数，整数最多 32 位，小数最多 6 位。'
  const from = instant(rateForm.effectiveFrom)
  if (!from) next.effectiveFrom = '请选择生效时间。'
  const until = instant(rateForm.effectiveUntil)
  if (rateForm.effectiveUntil && !until) next.effectiveUntil = '失效时间无效。'
  if (from && until && new Date(until).getTime() <= new Date(from).getTime()) next.effectiveUntil = '失效时间必须晚于生效时间。'
  if (from && rates.value.kind === 'success' && rates.value.data.some((rate) =>
    rate.meter === rateForm.meter && rate.resourceClass === resourceClass && Date.parse(rate.effectiveFrom) >= Date.parse(from),
  )) next.effectiveFrom = '生效时间必须晚于此计量项和类别的所有已发布版本，包括尚未生效的版本。'
  if (Object.keys(next).length > 0 || !from) {
    rateErrors.value = next
    return
  }
  rateErrors.value = {}
  const body: PublishRateVersion = {
    meter: rateForm.meter,
    resourceClass,
    creditsPerUnit: rateForm.creditsPerUnit,
    unit: rateForm.meter,
    effectiveFrom: from,
    ...(until ? { effectiveUntil: until } : {}),
  }
  pending.value = {
    title: '发布不可修改的费率版本？',
    action: '确认发布费率',
    description: `${resourceClass}：每 ${body.unit} 收取 ${body.creditsPerUnit} Credits。${formatTimestamp(from)} 起生效${until ? `，${formatTimestamp(until)} 失效` : '，未设置失效时间'}（${timeZone}）。发布后只能追加更晚的版本，不能撤销或改写已计量价格。`,
    submit: () => saveRate(body),
  }
}

async function saveRate(body: PublishRateVersion) {
  savingRate.value = true
  outcome.value = null
  try {
    const result = await publishRate({ headers: { 'Idempotency-Key': idempotencyKey() }, body })
    if (result.error) throw result.error
    outcome.value = { kind: 'success', diagnostic: makeDiagnostic('BILLING_RATE_PUBLISHED', `费率 ${result.data.meter} / ${result.data.resourceClass} 已发布。`) }
    rateForm.creditsPerUnit = ''
    await loadRates()
  } catch (error) {
    const diagnostic = diagnosticFromError(error, 'BILLING_RATE_PUBLISH_FAILED', '无法确认费率是否已发布，请先核对版本。')
    if (diagnostic.status === 409) diagnostic.nextStep = '请核对最新费率，选择更晚的生效时间。已计量并有价格的区间不能改价。'
    outcome.value = { kind: 'error', diagnostic }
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
