<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>评测</h1>
      <p>全平台评测记录。教师可按状态或提交筛选，打开详情查看判定与证据、触发重评或取消排队中的评测。重评不占用学生评测次数。</p>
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
            <template #id="{ row }"><code class="lw-mono">{{ shortId(row.id) }}</code></template>
            <template #submissionId="{ row }"><code class="lw-mono">{{ shortId(row.submissionId) }}</code></template>
            <template #status="{ row }">
              <GcpStatusPill :state="row.status" :label="EVALUATION_STATUS_LABEL[row.status] ?? row.status" size="sm" />
            </template>
            <template #verdict="{ row }">{{ row.result ? (VERDICT_LABEL[row.result.verdict] ?? row.result.verdict) : '—' }}</template>
            <template #score="{ row }">{{ row.result ? scoreText(row.result.score) : '—' }}</template>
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
import { experimentListEvaluations } from '@labweaver/client-sdk'
import type { Evaluation } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { diagnosticFromError, type AsyncState } from '@/types/async'
import { readCursorPage } from '@/utils/cursorPagination'
import { formatTimestamp, shortId } from '@/utils/format'
import { EVALUATION_STATUS_LABEL, VERDICT_LABEL, isInvalidEvidence, scoreText } from './labels'

const router = useRouter()
const evaluations = ref<AsyncState<Evaluation[]>>({ kind: 'idle' })
const statusFilter = ref('')
const submissionFilter = ref('')
let seen = new Set<string>()

const loading = computed(() => evaluations.value.kind === 'loading')
const columns: DataTableColumn[] = [
  { key: 'id', title: '评测 ID' },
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
function open(evaluation: Evaluation) {
  void router.push({ path: `/experiments/evaluations/${evaluation.id}` })
}

async function load() {
  evaluations.value = { kind: 'loading', message: '加载评测…' }
  seen = new Set<string>()
  try {
    const result = await readCursorPage((cursor) => experimentListEvaluations({ query: { limit: 50, ...(cursor ? { cursor } : {}) } }), undefined, seen)
    evaluations.value = result.items.length > 0 ? { kind: 'success', data: result.items } : { kind: 'empty' }
  } catch (error) {
    evaluations.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'EVALUATION_LIST_FAILED', '加载评测失败。') }
  }
}

onMounted(() => void load())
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