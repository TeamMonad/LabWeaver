<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>评测</h1>
      <p>这里只显示你有权查看的评测。点击编号查看进度和结果；尚未发布的结果按实验设置隐藏。</p>
    </header>

    <section class="md-card lw-card" aria-labelledby="evaluation-list-title">
      <div class="evaluation-list-header">
        <h2 id="evaluation-list-title">评测列表</h2>
        <label class="evaluation-filter">
          <span class="lw-field-label">状态</span>
          <AppSelect v-model="statusFilter" data-testid="evaluation-status-filter">
            <option value="">全部状态</option>
            <option v-for="(label, status) in EVALUATION_STATUS_LABEL" :key="status" :value="status">{{ label }}</option>
          </AppSelect>
        </label>
        <label class="evaluation-filter">
          <span class="lw-field-label">提交 ID</span>
          <input v-model.trim="submissionFilter" class="text-input lw-mono" placeholder="按提交筛选" data-testid="evaluation-submission-filter" />
        </label>
        <button type="button" class="text-button small" :disabled="loading" @click="load">刷新</button>
      </div>
      <AsyncStateView :state="evaluations" empty-text="还没有评测。" @retry="load">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="filtered(data)" aria-label="评测列表" interactive @row-click="open">
            <template #id="{ row }"><button type="button" class="text-button" @click.stop="open(row)">{{ shortId(row.id) }}</button></template>
            <template #experiment="{ row }">{{ experimentTitle(row.experimentId) }}</template>
            <template #submissionId="{ row }"><code class="lw-mono">{{ shortId(row.submissionId) }}</code></template>
            <template #status="{ row }">
              <GcpStatusPill :state="row.status" :label="EVALUATION_STATUS_LABEL[row.status] ?? row.status" size="sm" />
            </template>
            <template #verdict="{ row }">{{ verdict(row) }}</template>
            <template #score="{ row }">{{ row.result && !isInvalidEvidence(row.diagnosticCode, row.status) ? scoreText(row.result.score) : '—' }}</template>
            <template #diagnosticCode="{ row }">
              <span v-if="isInvalidEvidence(row.diagnosticCode, row.status)" data-testid="evaluation-invalid-flag">证据无效</span>
              <code v-else-if="row.diagnosticCode" class="lw-mono">{{ row.diagnosticCode }}</code>
              <span v-else>—</span>
            </template>
            <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import { experimentList, experimentListEvaluations } from '@labweaver/client-sdk'
import type { Evaluation } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { useCollection } from './teaching'
import { formatTimestamp, shortId } from '@/utils/format'
import { EVALUATION_STATUS_LABEL, VERDICT_LABEL, evaluationInFlight, isInvalidEvidence, scoreText } from './labels'

const router = useRouter()
const { state: evaluations, items, load, refresh } = useCollection(cursor => experimentListEvaluations({ query: { limit: 50, cursor } }), 'EVALUATION_LIST_FAILED', '评测')
const statusFilter = ref('')
const submissionFilter = ref('')
const polling = computed(() => items.value.some(item => evaluationInFlight(item.status)))
useVisiblePolling(refresh, polling, 5000, 15000)

const experimentNames = ref(new Map<string, string>())
async function loadExperimentNames() {
  try {
    const result = await experimentList({ query: { limit: 100 } })
    if (!result.error && result.data?.items) {
      experimentNames.value = new Map(result.data.items.map((item) => [item.id, item.title]))
    }
  } catch {
    // Non-critical enrichment: table falls back to short UUID.
  }
}
function experimentTitle(id: string | undefined): string {
  if (!id) return '—'
  return experimentNames.value.get(id) ?? shortId(id)
}
const loading = computed(() => evaluations.value.kind === 'loading')
const columns: DataTableColumn[] = [
  { key: 'id', title: '评测 ID' },
  { key: 'experiment', title: '实验' },
  { key: 'submissionId', title: '提交' },
  { key: 'status', title: '状态' },
  { key: 'verdict', title: '判定' },
  { key: 'score', title: '得分' },
  { key: 'diagnosticCode', title: '诊断' },
  { key: 'createdAt', title: '创建时间' },
]

function filtered(data: Evaluation[]): Evaluation[] {
  return data.filter((evaluation) => {
    if (statusFilter.value && evaluation.status !== statusFilter.value) return false
    if (submissionFilter.value && !evaluation.submissionId.includes(submissionFilter.value)) return false
    return true
  })
}
function verdict(row: Evaluation) {
  if (row.status === 'manually_graded') return '人工评分，详见成绩册'
  if (isInvalidEvidence(row.diagnosticCode, row.status)) return '待复核'
  if (row.result) return VERDICT_LABEL[row.result.verdict] ?? row.result.verdict
  return row.status === 'valid' ? '结果暂不可见' : '—'
}
function open(evaluation: Evaluation) {
  void router.push({ path: `/experiments/evaluations/${evaluation.id}` })
}

onMounted(() => {
  void load()
  void loadExperimentNames()
})
</script>

<style scoped>
.evaluation-list-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-3);
  margin-bottom: var(--space-3);
}
.evaluation-list-header h2 { font: var(--md-sys-title-medium); margin-right: auto; }
.evaluation-filter { display: grid; gap: var(--space-1); }
</style>