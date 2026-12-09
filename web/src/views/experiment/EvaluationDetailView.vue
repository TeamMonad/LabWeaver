<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>评测详情</h1>
      <p>评测的判定、得分、测试点与证据。证据无效的评测会转人工复核，不会记为 0 分。</p>
    </header>

    <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" :severity="actionDiagnostic.severity" />

    <AsyncStateView :state="evaluationState" empty-text="评测不存在。" @retry="load">
      <template #success="{ data: evaluation }">
        <div class="evaluation-detail">
          <section v-if="invalidEvidence" class="md-card lw-card evaluation-invalid" aria-labelledby="eval-invalid-title" data-testid="evaluation-invalid">
            <h2 id="eval-invalid-title">证据无效，转人工复核</h2>
            <p>评分器未能产生可信证据（例如探测用户或密钥已被删除）。这次评测<b>不计为 0 分</b>，已转交教师人工复核；复核前成绩册会标记为待评。</p>
          </section>

          <section class="md-card lw-card" aria-labelledby="eval-overview-title">
            <div class="section-header">
              <h2 id="eval-overview-title">概览</h2>
              <GcpStatusPill :state="evaluation.status" :label="EVALUATION_STATUS_LABEL[evaluation.status] ?? evaluation.status" />
            </div>
            <dl class="evaluation-overview">
              <div><dt>评测 ID</dt><dd><code class="lw-mono">{{ shortId(evaluation.id) }}</code></dd></div>
              <div><dt>提交 ID</dt><dd><code class="lw-mono">{{ shortId(evaluation.submissionId) }}</code></dd></div>
              <div><dt>源 Release</dt><dd><code class="lw-mono">{{ shortId(evaluation.sourceReleaseId) }}</code></dd></div>
              <div><dt>目标 Release</dt><dd><code class="lw-mono">{{ shortId(evaluation.targetReleaseId) }}</code></dd></div>
              <div v-if="evaluation.resourceId"><dt>资源 ID</dt><dd><code class="lw-mono">{{ shortId(evaluation.resourceId) }}</code></dd></div>
              <div v-if="evaluation.diagnosticCode"><dt>诊断码</dt><dd><code class="lw-mono">{{ evaluation.diagnosticCode }}</code></dd></div>
              <div><dt>创建时间</dt><dd>{{ formatTimestamp(evaluation.createdAt) }}</dd></div>
            </dl>
            <div class="lw-actions">
              <button v-if="evaluationInFlight(evaluation.status)" type="button" class="danger-button" data-testid="evaluation-cancel" @click="cancelOpen = true">取消评测</button>
              <button v-if="evaluation.result || isStaff" type="button" class="text-button" data-testid="evaluation-regrade-open" @click="openRegrade">重评</button>
            </div>
          </section>

          <section v-if="evaluation.result" class="md-card lw-card" aria-labelledby="eval-result-title">
            <h2 id="eval-result-title">评测结果</h2>
            <div class="evaluation-verdict" data-testid="evaluation-verdict">
              <span class="lw-field-label">判定</span>
              <GcpStatusPill :state="evaluation.result.verdict" :label="VERDICT_LABEL[evaluation.result.verdict] ?? evaluation.result.verdict" :tone="verdictTone(evaluation.result.verdict)" />
              <span class="evaluation-score" data-testid="evaluation-score">得分：{{ scoreText(evaluation.result.score) }}</span>
            </div>
            <p v-if="evaluation.result.feedback" class="evaluation-feedback" data-testid="evaluation-feedback">{{ evaluation.result.feedback }}</p>

            <h3>测试点</h3>
            <DataTable v-if="evaluation.result.tests.length" :columns="testColumns" :rows="evaluation.result.tests" aria-label="测试点">
              <template #name="{ row }"><code class="lw-mono">{{ row.name }}</code></template>
              <template #status="{ row }">
                <GcpStatusPill :state="row.status" :label="TEST_STATUS_LABEL[row.status] ?? row.status" size="sm" />
              </template>
              <template #feedback="{ row }">{{ row.feedback ?? '—' }}</template>
            </DataTable>
            <p v-else class="lw-hint">没有测试点记录。</p>

            <template v-if="evaluation.result.artifacts.length">
              <h3>证据文件</h3>
              <ul class="evaluation-artifacts">
                <li v-for="artifact in evaluation.result.artifacts" :key="artifact.path">
                  <code class="lw-mono">{{ artifact.path }}</code>
                  <span class="lw-hint">{{ artifact.mediaType }}</span>
                </li>
              </ul>
            </template>
          </section>
          <section v-else-if="!invalidEvidence" class="md-card lw-card">
            <p class="lw-hint">评测还没有产生结果。</p>
          </section>
        </div>
      </template>
    </AsyncStateView>

    <FormDialog :open="regradeOpen" title="重新评测" :busy="regradeBusy" @close="regradeOpen = false">
      <p class="lw-hint">重评由教师或助教触发，不占用学生的评测次数。可按需指定目标 Release。</p>
      <label class="lw-field">
        <span class="lw-field-label">目标 Release ID（可选）</span>
        <input v-model.trim="regradeForm.targetReleaseId" class="text-input lw-mono" data-testid="regrade-target" />
      </label>
      <template #actions>
        <button type="button" class="text-button" @click="regradeOpen = false">取消</button>
        <button type="button" class="filled-button" :disabled="regradeBusy" data-testid="regrade-submit" @click="runRegrade">重评</button>
      </template>
    </FormDialog>

    <ConfirmDialog
      :open="cancelOpen"
      title="取消评测"
      description="取消后这次评测不再产生结果，已排队或运行中的评测会被中止。"
      confirm-text="取消评测"
      severity="warning"
      @confirm="runCancel"
      @cancel="cancelOpen = false"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { useRoute } from 'vue-router'
import { experimentCancelEvaluation, experimentGetEvaluation, experimentRegrade } from '@labweaver/client-sdk'
import type { Evaluation, Verdict } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import { useMe } from '@/composables/useAccount'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { EVALUATION_STATUS_LABEL, TEST_STATUS_LABEL, VERDICT_LABEL, evaluationInFlight, isInvalidEvidence, scoreText } from './labels'

const route = useRoute()
const evaluationId = computed(() => (typeof route.params.evaluationId === 'string' ? route.params.evaluationId : null))
const { me, load: loadMe } = useMe()

const evaluationState = ref<AsyncState<Evaluation>>({ kind: 'idle' })
const actionDiagnostic = ref<(DiagnosticViewModel & { severity?: 'error' | 'warning' | 'info' }) | null>(null)
const regradeOpen = ref(false)
const regradeBusy = ref(false)
const regradeForm = ref({ targetReleaseId: '' })
const cancelOpen = ref(false)

const isStaff = computed(() => {
  if (me.value.kind !== 'success') return false
  const roles = me.value.data.roles
  return roles.includes('teacher') || roles.includes('platform_admin')
})
const evaluation = computed(() => (evaluationState.value.kind === 'success' ? evaluationState.value.data : null))
const invalidEvidence = computed(() => {
  const current = evaluation.value
  return current ? isInvalidEvidence(current.diagnosticCode, current.status) : false
})

const testColumns: DataTableColumn[] = [
  { key: 'name', title: '测试点' },
  { key: 'status', title: '结果' },
  { key: 'feedback', title: '反馈' },
]

function verdictTone(verdict: Verdict): 'success' | 'running' | 'warning' | 'error' | 'neutral' {
  switch (verdict) {
    case 'accepted':
      return 'success'
    case 'partial':
      return 'warning'
    case 'wrong_answer':
    case 'runtime_error':
      return 'error'
    default:
      return 'neutral'
  }
}

async function load() {
  const id = evaluationId.value
  if (!id) {
    evaluationState.value = { kind: 'error', diagnostic: makeDiagnostic('EVALUATION_ID_MISSING', '缺少评测 ID。', false) }
    return
  }
  await loadMe()
  evaluationState.value = { kind: 'loading', message: '加载评测…' }
  const result = await experimentGetEvaluation({ path: { id } })
  if (result.error) {
    evaluationState.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'EVALUATION_LOAD_FAILED', '加载评测失败。') }
    return
  }
  evaluationState.value = { kind: 'success', data: result.data }
}

function openRegrade() {
  regradeForm.value = { targetReleaseId: '' }
  regradeOpen.value = true
}
async function runRegrade() {
  const id = evaluationId.value
  if (!id) return
  regradeBusy.value = true
  try {
    const result = await experimentRegrade({
      path: { id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { targetReleaseId: regradeForm.value.targetReleaseId.trim() || null },
    })
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'EVALUATION_REGRADE_FAILED', '重评失败。')
      return
    }
    regradeOpen.value = false
    actionDiagnostic.value = { ...makeDiagnostic('EVALUATION_REGRADE_OK', '重评已受理，不占用学生评测次数。', false), retryable: false, severity: 'info' }
    await load()
  } finally {
    regradeBusy.value = false
  }
}
async function runCancel() {
  const id = evaluationId.value
  cancelOpen.value = false
  if (!id) return
  const result = await experimentCancelEvaluation({ path: { id }, headers: { 'Idempotency-Key': idempotencyKey() } })
  if (result.error) {
    actionDiagnostic.value = diagnosticFromError(result.error, 'EVALUATION_CANCEL_FAILED', '取消评测失败。')
    return
  }
  actionDiagnostic.value = { ...makeDiagnostic('EVALUATION_CANCEL_OK', '评测已取消。', false), retryable: false, severity: 'info' }
  await load()
}

onMounted(() => void load())
</script>

<style scoped>
.evaluation-detail { display: grid; gap: var(--space-4); }
.evaluation-invalid { border-left: 4px solid var(--md-sys-color-error); }
.evaluation-invalid h2 { font: var(--md-sys-title-medium); }
.section-header { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-3); margin-bottom: var(--space-3); }
.section-header h2 { font: var(--md-sys-title-medium); margin-right: auto; }
.evaluation-overview { display: grid; grid-template-columns: repeat(auto-fill, minmax(220px, 1fr)); gap: var(--space-3); }
.evaluation-overview dt { font: var(--md-sys-label-medium); color: var(--md-sys-color-on-surface-variant); }
.evaluation-overview dd { margin: 0; font: var(--md-sys-body-medium); }
.evaluation-verdict { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-3); margin-bottom: var(--space-3); }
.evaluation-score { font: var(--md-sys-title-small); }
.evaluation-feedback { font: var(--md-sys-body-medium); }
.evaluation-artifacts { display: grid; gap: var(--space-1); list-style: none; }
.evaluation-artifacts li { display: flex; gap: var(--space-2); align-items: center; }
h3 { font: var(--md-sys-title-small); margin-top: var(--space-3); }
</style>