<template>
  <div class="usage-admin-view">
    <header class="page-header">
      <h1>用量</h1>
      <p>Sandbox 会话数、命令执行数和会话时长。会话时长只计入与所选时间范围重叠的部分；尚未删除的会话计到当前时刻。资源小时与 GPU 小时在 Credits 计量上线后提供。</p>
    </header>

    <section class="md-card form-card" aria-labelledby="usage-query-title">
      <h2 id="usage-query-title">Sandbox 用量</h2>
      <form class="query" novalidate @submit.prevent="load">
        <label class="field">
          <span class="field-label">分组</span>
          <AppSelect v-model="groupBy" aria-label="分组">
            <option v-for="group in GROUPS" :key="group" :value="group">{{ GROUP_LABEL[group] }}</option>
          </AppSelect>
        </label>
        <label class="field">
          <span class="field-label">开始日期</span>
          <input v-model="fromDay" type="date" class="text-input" data-testid="usage-from" />
        </label>
        <label class="field">
          <span class="field-label">结束日期（含当天）</span>
          <input v-model="toDay" type="date" class="text-input" data-testid="usage-to" />
        </label>
        <div class="actions">
          <button type="submit" class="filled-button small" :disabled="busy" data-testid="usage-query">查询</button>
          <button type="button" class="outlined-button small" :disabled="busy" data-testid="usage-csv" @click="downloadCsv">下载 CSV</button>
        </div>
      </form>
      <p v-if="formError" class="field-error" role="alert" data-testid="usage-form-error">{{ formError }}</p>
      <DiagnosticBanner v-if="csvDiagnostic" :diagnostic="csvDiagnostic" />
    </section>

    <section aria-labelledby="usage-result-title">
      <h2 id="usage-result-title" class="list-title">结果</h2>
      <AsyncStateView :state="report" empty-text="所选时间范围内没有 Sandbox 会话。" @retry="load">
        <template #success="{ data }">
          <p class="hint">{{ formatTimestamp(data.from) }} 至 {{ formatTimestamp(data.to) }}（不含），按{{ GROUP_LABEL[data.groupBy] }}分组。</p>
          <DataTable :columns="columns" :rows="data.items" aria-label="Sandbox 用量">
            <template #key="{ row }"><code>{{ row.key || '（空）' }}</code></template>
            <template #sessionSeconds="{ row }">{{ formatDuration(row.sessionSeconds) }}</template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>
  </div>
</template>

<script setup lang="ts">
import { ref } from 'vue'
import { getAdminSandboxUsage } from '@labweaver/client-sdk'
import type { SandboxUsageGroup, SandboxUsageReport } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { formatTimestamp } from '@/utils/format'
import { GROUP_LABEL, formatDuration, localDate, usageWindow } from '@/utils/usage'

const GROUPS: SandboxUsageGroup[] = ['consumer', 'project', 'subject', 'profile']

const today = new Date()
const groupBy = ref<SandboxUsageGroup>('consumer')
const fromDay = ref(localDate(today))
const toDay = ref(localDate(today))
const report = ref<AsyncState<SandboxUsageReport>>({ kind: 'idle' })
const formError = ref('')
const busy = ref(false)
const csvDiagnostic = ref<DiagnosticViewModel | null>(null)

const columns: DataTableColumn[] = [
  { key: 'key', title: '分组键' },
  { key: 'sessions', title: '会话数', align: 'end' },
  { key: 'executions', title: '执行数', align: 'end' },
  { key: 'sessionSeconds', title: '会话时长', align: 'end' },
]

function window(): { from: string; to: string } | null {
  const range = usageWindow(fromDay.value, toDay.value)
  formError.value = 'error' in range ? range.error : ''
  return 'error' in range ? null : range
}

async function load() {
  const range = window()
  if (!range) return
  busy.value = true
  report.value = { kind: 'loading', message: '统计用量…' }
  try {
    const result = await getAdminSandboxUsage({ query: { ...range, groupBy: groupBy.value } })
    if (result.error) {
      report.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'SANDBOX_USAGE_FAILED', '统计用量失败。') }
      return
    }
    report.value = result.data.items.length > 0 ? { kind: 'success', data: result.data } : { kind: 'empty' }
  } finally {
    busy.value = false
  }
}

/** The server renders the CSV (formula-safe quoting); the page only saves it. */
async function downloadCsv() {
  const range = window()
  if (!range) return
  busy.value = true
  csvDiagnostic.value = null
  try {
    const result = await getAdminSandboxUsage({ query: { ...range, groupBy: groupBy.value, format: 'csv' }, responseType: 'text' })
    if (result.error) {
      csvDiagnostic.value = diagnosticFromError(result.error, 'SANDBOX_USAGE_CSV_FAILED', '导出 CSV 失败。')
      return
    }
    const body: unknown = result.data
    if (typeof body !== 'string') {
      csvDiagnostic.value = makeDiagnostic('SANDBOX_USAGE_CSV_INVALID', '平台没有返回 CSV 内容。')
      return
    }
    const url = URL.createObjectURL(new Blob([body], { type: 'text/csv;charset=utf-8' }))
    const link = document.createElement('a')
    link.href = url
    link.download = `sandbox-usage-${groupBy.value}-${fromDay.value}-${toDay.value}.csv`
    link.click()
    URL.revokeObjectURL(url)
  } finally {
    busy.value = false
  }
}

void load()
</script>

<style scoped>
.usage-admin-view {
  display: grid;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}

.page-header h1 {
  font: var(--md-sys-headline-small);
}

.page-header p,
.hint {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}

.form-card {
  display: grid;
  gap: var(--space-3);
  padding: var(--space-5);
}

.form-card h2,
.list-title {
  font: var(--md-sys-title-medium);
  margin-bottom: var(--space-2);
}

.query {
  display: flex;
  flex-wrap: wrap;
  align-items: end;
  gap: var(--space-3);
}

.field {
  display: grid;
  gap: var(--space-1);
  min-width: 180px;
}

.field-label {
  font: var(--md-sys-label-medium);
}

.field-error {
  color: var(--md-sys-color-error);
  font: var(--md-sys-body-small);
}

.actions {
  display: flex;
  gap: var(--space-2);
}
</style>
