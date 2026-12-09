<template>
  <div class="project-billing-panel">
    <AsyncStateView :state="account" empty-text="没有计费信息。" @retry="load">
      <template #success="{ data }">
        <dl class="billing-summary" data-testid="billing-summary">
          <div>
            <dt>余额</dt>
            <dd data-testid="billing-balance">{{ data.balance }}</dd>
          </div>
          <div>
            <dt>已花费</dt>
            <dd data-testid="billing-spent">{{ data.spent }}</dd>
          </div>
          <div>
            <dt>账户版本</dt>
            <dd>{{ data.revision }}</dd>
          </div>
        </dl>
      </template>
    </AsyncStateView>

    <section aria-labelledby="billing-alert-title">
      <h3 id="billing-alert-title">余额提醒</h3>
      <AsyncStateView :state="alert" empty-text="这个项目还没有设置余额提醒阈值。" @retry="load">
        <template #success="{ data }">
          <p class="lw-hint" data-testid="billing-alert-threshold">
            当前阈值 {{ data.threshold }} Credits。
            <span v-if="data.belowNotifiedAt">低于阈值时已提醒于 {{ formatTimestamp(data.belowNotifiedAt) }}。</span>
            <span v-if="data.zeroNotifiedAt">余额为零时已提醒于 {{ formatTimestamp(data.zeroNotifiedAt) }}。</span>
          </p>
        </template>
      </AsyncStateView>
      <form class="lw-form-row" novalidate @submit.prevent="saveAlert">
        <label class="lw-field">
          <span class="lw-field-label">提醒阈值（Credits）</span>
          <input v-model.trim="threshold" class="text-input lw-mono" inputmode="decimal" placeholder="例如 50" data-testid="billing-alert-input" />
          <span v-if="thresholdError" class="lw-form-error">{{ thresholdError }}</span>
        </label>
        <button type="submit" class="filled-button small" :disabled="savingAlert" data-testid="billing-alert-save">保存阈值</button>
      </form>
      <p class="lw-hint">余额低于阈值或降到零时，平台给项目 owner 发站内通知；改阈值后提醒状态会重新计算。</p>
      <DiagnosticBanner v-if="alertOutcome" :diagnostic="alertOutcome.diagnostic" :severity="alertOutcome.kind === 'success' ? 'info' : 'error'" />
    </section>

    <section aria-labelledby="billing-history-title">
      <h3 id="billing-history-title">明细</h3>
      <div class="lw-tabs" role="tablist" aria-label="计费明细">
        <button
          v-for="(label, tab) in HISTORY_TABS"
          :key="tab"
          type="button"
          role="tab"
          class="lw-tab"
          :class="{ active: history === tab }"
          :aria-selected="history === tab"
          :data-testid="`billing-history-${tab}`"
          @click="history = tab"
        >{{ label }}</button>
      </div>
      <AsyncStateView :state="rows" empty-text="这一类记录还没有内容。" @retry="loadHistory">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="data" :aria-label="HISTORY_TABS[history]">
            <template #createdAt="{ row }">{{ formatTimestamp(String(row.createdAt)) }}</template>
            <template #startsAt="{ row }">{{ row.startsAt ? formatTimestamp(String(row.startsAt)) : '—' }}</template>
            <template #endsAt="{ row }">{{ row.endsAt ? formatTimestamp(String(row.endsAt)) : '—' }}</template>
            <template #kind="{ row }">{{ OPERATION_KIND_LABEL[String(row.kind)] ?? String(row.kind) }}</template>
            <template #meter="{ row }"><code class="lw-mono">{{ String(row.meter ?? '—') }}</code></template>
            <template #resourceClass="{ row }"><code class="lw-mono">{{ String(row.resourceClass ?? '—') }}</code></template>
            <template #resourceId="{ row }"><code class="lw-mono">{{ row.resourceId ? shortId(String(row.resourceId)) : '—' }}</code></template>
            <template #amount="{ row }">{{ String(row.amount ?? '—') }}</template>
            <template #quantity="{ row }">{{ String(row.quantity ?? '—') }}</template>
            <template #allocated="{ row }">{{ String(row.allocated ?? '—') }}</template>
            <template #reason="{ row }">{{ row.reason ? String(row.reason) : '—' }}</template>
            <template #id="{ row }"><code class="lw-mono">{{ shortId(String(row.id)) }}</code></template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>
  </div>
</template>

<script setup lang="ts">
import { ref, watch } from 'vue'
import {
  getProjectBalanceAlert,
  getProjectCreditAccount,
  listProjectCharges,
  listProjectCreditEntries,
  listProjectUsage,
  putProjectBalanceAlert,
} from '@labweaver/client-sdk'
import type { BalanceAlert, CreditAccount } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'

const HISTORY_TABS = { entries: '流水', usage: '用量', charges: '扣费' } as const
type History = keyof typeof HISTORY_TABS
const OPERATION_KIND_LABEL: Record<string, string> = { grant: '发放', transfer: '转移', adjust: '调整', reverse: '冲正' }
const DECIMAL = /^\d+(\.\d{1,6})?$/

const props = defineProps<{ projectId: string }>()

const account = ref<AsyncState<CreditAccount>>({ kind: 'idle' })
const alert = ref<AsyncState<BalanceAlert>>({ kind: 'idle' })
const rows = ref<AsyncState<Record<string, unknown>[]>>({ kind: 'idle' })
const history = ref<History>('entries')
const threshold = ref('')
const thresholdError = ref('')
const savingAlert = ref(false)
const alertOutcome = ref<{ kind: 'success' | 'error'; diagnostic: DiagnosticViewModel } | null>(null)

const columns: DataTableColumn[] = [
  { key: 'createdAt', title: '时间' },
  { key: 'kind', title: '类型' },
  { key: 'meter', title: '计量项' },
  { key: 'resourceClass', title: '资源类别' },
  { key: 'resourceId', title: '资源' },
  { key: 'allocated', title: '分配量', align: 'end' },
  { key: 'quantity', title: '用量', align: 'end' },
  { key: 'amount', title: 'Credits', align: 'end' },
  { key: 'startsAt', title: '开始' },
  { key: 'endsAt', title: '结束' },
  { key: 'reason', title: '原因', truncate: true },
  { key: 'id', title: '记录 ID' },
]

async function load() {
  const projectId = props.projectId
  account.value = { kind: 'loading', message: '加载 Credits 账户…' }
  alert.value = { kind: 'loading', message: '加载余额提醒…' }
  const [accountResult, alertResult] = await Promise.all([
    getProjectCreditAccount({ path: { projectId } }),
    getProjectBalanceAlert({ path: { projectId } }),
  ])
  if (projectId !== props.projectId) return
  if (accountResult.error) {
    account.value = { kind: 'error', diagnostic: diagnosticFromError(accountResult.error, 'BILLING_ACCOUNT_LOAD_FAILED', '加载 Credits 账户失败。') }
  } else {
    account.value = { kind: 'success', data: accountResult.data }
  }
  // A project without a threshold answers 404: that is an empty threshold, not a failure.
  if (alertResult.error) {
    alert.value = { kind: 'empty' }
    threshold.value = ''
  } else {
    alert.value = { kind: 'success', data: alertResult.data }
    threshold.value = alertResult.data.threshold
  }
}

async function loadHistory() {
  const projectId = props.projectId
  rows.value = { kind: 'loading', message: '加载明细…' }
  const query = { limit: 50 }
  const result = history.value === 'entries'
    ? await listProjectCreditEntries({ path: { projectId }, query })
    : history.value === 'usage'
      ? await listProjectUsage({ path: { projectId }, query })
      : await listProjectCharges({ path: { projectId }, query })
  if (projectId !== props.projectId) return
  if (result.error) {
    rows.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'BILLING_HISTORY_LOAD_FAILED', '加载明细失败。') }
    return
  }
  rows.value = result.data.items.length ? { kind: 'success', data: result.data.items } : { kind: 'empty' }
}

async function saveAlert() {
  const value = threshold.value.trim()
  if (!DECIMAL.test(value) || Number(value) <= 0) {
    thresholdError.value = '阈值为正数，最多 6 位小数，例如 50。'
    return
  }
  thresholdError.value = ''
  savingAlert.value = true
  alertOutcome.value = null
  try {
    const result = await putProjectBalanceAlert({
      path: { projectId: props.projectId },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { threshold: value },
    })
    if (result.error) {
      alertOutcome.value = { kind: 'error', diagnostic: adminFailure(result.error, 'BILLING_ALERT_SAVE_FAILED', '保存余额提醒阈值失败。').diagnostic }
      return
    }
    alert.value = { kind: 'success', data: result.data }
    threshold.value = result.data.threshold
    alertOutcome.value = { kind: 'success', diagnostic: makeDiagnostic('BILLING_ALERT_SAVED', '余额提醒阈值已保存。') }
  } finally {
    savingAlert.value = false
  }
}

watch(() => props.projectId, () => {
  alertOutcome.value = null
  void load()
  void loadHistory()
}, { immediate: true })

watch(history, () => void loadHistory())
</script>

<style scoped>
.project-billing-panel { display: grid; gap: var(--space-4); }
.project-billing-panel h3 { font: var(--md-sys-title-small); }
.billing-summary {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(140px, 1fr));
  gap: var(--space-3);
  margin: 0;
}
.billing-summary div { display: grid; gap: 2px; }
.billing-summary dt { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.billing-summary dd {
  margin: 0;
  font: var(--md-sys-title-medium);
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
</style>
