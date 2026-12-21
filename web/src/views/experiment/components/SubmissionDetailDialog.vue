<template>
  <FormDialog :open="open" title="提交详情" :busy="false" @close="emit('close')">
    <div v-if="submission" class="submission-detail">
      <section class="submission-section" aria-labelledby="submission-manifest-title">
        <h3 id="submission-manifest-title">冻结文件</h3>
        <p class="lw-hint">
          状态：<GcpStatusPill :state="submission.status" :label="SUBMISSION_STATUS_LABEL[submission.status] ?? submission.status" size="sm" />
          <span v-if="submission.late" class="submission-late" data-testid="submission-late">迟交</span>
          · 提交于 {{ formatTimestamp(submission.createdAt) }}
        </p>
        <ul v-if="submission.manifest.length" class="submission-manifest">
          <li v-for="file in submission.manifest" :key="file.artifactId">
            <code class="lw-mono">{{ file.path }}</code>
            <span class="lw-hint">{{ formatBytes(file.size) }} · {{ truncateSha256(file.sha256) }}</span>
          </li>
        </ul>
        <p v-else class="lw-hint">没有冻结文件。</p>
      </section>

      <section class="submission-section" aria-labelledby="submission-evaluations-title">
        <div class="section-header">
          <h3 id="submission-evaluations-title">评测</h3>
          <button v-if="canEvaluate" type="button" class="outlined-button small" :disabled="evaluating" data-testid="submission-evaluate" @click="triggerEvaluation">{{ reevalLabel }}</button>
        </div>
        <p v-if="!attempts.length" class="lw-hint">{{ submission.status === 'freeze_failed' ? '冻结失败。请检查文件与资源后重新提交。' : '暂无评测记录。' }}</p>
        <ul v-else class="submission-evaluations">
          <li v-for="evaluation in attempts" :key="evaluation.id">
            <GcpStatusPill :state="evaluation.status" :label="EVALUATION_STATUS_LABEL[evaluation.status] ?? evaluation.status" size="sm" />
            <span v-if="evaluation.status === 'manually_graded'">{{ evaluationHint(evaluation.status) }}</span>
            <span v-else-if="isInvalidEvidence(evaluation.diagnosticCode, evaluation.status)" data-testid="submission-invalid-evidence">证据无效，转人工复核</span>
            <span v-else-if="evaluation.result">{{ VERDICT_LABEL[evaluation.result.verdict] ?? evaluation.result.verdict }} · {{ scoreText(evaluation.result.score) }}</span>
            <span v-else>{{ evaluationHint(evaluation.status) }}</span>
            <code v-if="evaluation.diagnosticCode">{{ evaluation.diagnosticCode }}</code>
            <button type="button" class="text-button small" :aria-label="`${actionLabel(evaluation)} · ${formatTimestamp(evaluation.createdAt)}`" :data-testid="`submission-evaluation-open-${evaluation.id}`" @click="openEvaluation(evaluation)">{{ actionLabel(evaluation) }}</button>
          </li>
        </ul>
      </section>

      <section class="submission-section" aria-labelledby="submission-appeals-title">
        <h3 id="submission-appeals-title">申诉</h3>
        <AsyncStateView :state="appeals" empty-text="还没有申诉。" @retry="loadAppeals">
          <template #success="{ data }">
            <ul class="submission-appeals">
              <li v-for="appeal in data" :key="appeal.id" class="appeal-item">
                <div class="appeal-head">
                  <GcpStatusPill :state="appeal.status" :label="APPEAL_STATUS_LABEL[appeal.status] ?? appeal.status" size="sm" />
                  <span class="lw-hint">{{ appeal.actor }} · {{ formatTimestamp(appeal.createdAt) }}</span>
                </div>
                <p class="appeal-request" data-testid="appeal-request">{{ appeal.request }}</p>
                <p v-if="appeal.response" class="appeal-response">处理意见：{{ appeal.response }}</p>
                <template v-if="isStaff && !archived && appeal.status === 'pending'">
                  <button type="button" class="text-button small" :data-testid="`appeal-resolve-open-${appeal.id}`" @click="openResolve(appeal)">处理申诉</button>
                </template>
              </li>
            </ul>
          </template>
        </AsyncStateView>

        <form v-if="!isStaff && !archived && submission.status === 'frozen'" class="lw-form appeal-create" @submit.prevent="createAppeal">
          <label class="lw-field lw-field--wide">
            <span class="lw-field-label">申诉理由</span>
            <textarea v-model="appealRequest" class="text-input" rows="3" placeholder="说明你认为评分有误的理由" data-testid="appeal-request-input"></textarea>
          </label>
          <div class="lw-actions">
            <button type="submit" class="filled-button small" :disabled="appealBusy || !appealRequest.trim()" data-testid="appeal-submit">提交申诉</button>
          </div>
        </form>
      </section>
    </div>

    <DiagnosticBanner v-if="diagnostic && !resolveOpen" :diagnostic="diagnostic" :retryable="false" />
    <template #actions>
      <button type="button" class="text-button" @click="emit('close')">关闭</button>
    </template>
  </FormDialog>

  <FormDialog :open="resolveOpen" title="处理申诉" :busy="resolveBusy" @close="resolveOpen = false">
    <label class="lw-field lw-field--wide">
      <span class="lw-field-label">处理意见</span>
      <textarea v-model="resolveForm.response" class="text-input" rows="3" data-testid="appeal-response"></textarea>
    </label>
    <label class="appeal-regrade">
      <input v-model="resolveForm.regrade" type="checkbox" data-testid="appeal-regrade" />
      <span>同意重评（重评不占用学生评测次数）</span>
    </label>
    <label v-if="resolveForm.regrade" class="lw-field">
      <span class="lw-field-label">重评版本</span>
      <select v-model="resolveForm.targetReleaseId" class="text-input" data-testid="appeal-target-release">
        <option value="">原提交版本</option>
        <option v-for="version in releases" :key="version.id" :value="version.id">v{{ version.version }} · {{ version.snapshot.title }}</option>
      </select>
    </label>
    <DiagnosticBanner v-if="diagnostic" :diagnostic="diagnostic" :retryable="false" />
    <span v-if="resolveError" class="lw-form-error" data-testid="appeal-resolve-error">{{ resolveError }}</span>
    <template #actions>
      <button type="button" class="text-button" @click="resolveOpen = false">取消</button>
      <button type="button" class="filled-button" :disabled="resolveBusy" data-testid="appeal-resolve-submit" @click="submitResolve">确定</button>
    </template>
  </FormDialog>
</template>

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { watchCourseDenial } from '../teaching'
import {
  experimentAppeal,
  experimentEvaluate,
  experimentListAppeals,
  experimentResolveAppeal,
} from '@labweaver/client-sdk'
import type { Appeal, Evaluation, ExperimentResolveAppeal, Release, Submission } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { formatBytes, formatTimestamp, idempotencyKey, truncateSha256 } from '@/utils/format'
import { APPEAL_STATUS_LABEL, EVALUATION_STATUS_LABEL, SUBMISSION_STATUS_LABEL, VERDICT_LABEL, evaluationHint, evaluationInFlight, isInvalidEvidence, scoreText } from '../labels'

const props = defineProps<{ open: boolean; submission: Submission; isStaff: boolean; archived: boolean; releases: Release[]; attempts: Evaluation[]; experimentId: string }>()
const canEvaluate = computed(() => !props.isStaff && !props.archived && props.submission.status === 'frozen'
  && props.attempts.length > 0 && !props.attempts.some(e => evaluationInFlight(e.status) || isInvalidEvidence(e.diagnosticCode, e.status)))
const evalLimit = computed(() => props.releases.find(r => r.id === props.submission.releaseId)?.snapshot.evalLimit ?? 0)
const reevalLabel = computed(() => {
  if (!evalLimit.value) return '再次评测（次数不限）'
  const used = props.attempts.length
  const remaining = Math.max(0, evalLimit.value - used)
  return `再次评测（本提交已用 ${used} 次，上限 ${evalLimit.value}，约余 ${remaining} 次）`
})
const emit = defineEmits<{ close: []; resolved: [] }>()
const router = useRouter()

const appeals = ref<AsyncState<Appeal[]>>({ kind: 'idle' })
const diagnostic = ref<DiagnosticViewModel | null>(null)
watchCourseDenial(() => diagnostic.value, () => appeals.value.kind === 'error' ? appeals.value.diagnostic : null)
const evaluating = ref(false)
const appealRequest = ref('')
const appealBusy = ref(false)
const resolveOpen = ref(false)
const resolveBusy = ref(false)
const resolveForm = ref<{ appealId: string; response: string; regrade: boolean; targetReleaseId: string }>({ appealId: '', response: '', regrade: false, targetReleaseId: '' })
const resolveError = ref('')

watch(() => [props.open, props.submission?.id], ([open]) => {
  if (open && props.submission) {
    diagnostic.value = null
    appealRequest.value = ''
    void loadAppeals()
  }
}, { immediate: true })

async function loadAppeals() {
  const submissionId = props.submission?.id
  if (!submissionId) return
  appeals.value = { kind: 'loading' }
  try {
    const result = await experimentListAppeals({ path: { id: submissionId }, query: { limit: 50 } })
    if (result.error) {
      appeals.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'SUBMISSION_APPEALS_FAILED', '加载申诉失败。') }
      return
    }
    appeals.value = result.data.items.length > 0 ? { kind: 'success', data: result.data.items } : { kind: 'empty' }
  } catch (error) {
    appeals.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'SUBMISSION_APPEALS_FAILED', '加载申诉失败。') }
  }
}

async function triggerEvaluation() {
  const submissionId = props.submission?.id
  if (!submissionId) return
  evaluating.value = true
  try {
    const result = await experimentEvaluate({ headers: { 'Idempotency-Key': idempotencyKey() }, body: { submissionId } })
    if (result.error) {
      diagnostic.value = diagnosticFromError(result.error, 'SUBMISSION_EVALUATE_FAILED', '触发评测失败。')
      return
    }
    diagnostic.value = null
    emit('resolved')
  } finally {
    evaluating.value = false
  }
}

async function createAppeal() {
  const submissionId = props.submission?.id
  if (!submissionId || !appealRequest.value.trim()) return
  appealBusy.value = true
  try {
    const result = await experimentAppeal({ headers: { 'Idempotency-Key': idempotencyKey() }, path: { id: submissionId }, body: { request: appealRequest.value.trim() } })
    if (result.error) {
      diagnostic.value = diagnosticFromError(result.error, 'SUBMISSION_APPEAL_FAILED', '提交申诉失败。')
      return
    }
    appealRequest.value = ''
    await loadAppeals()
  } finally {
    appealBusy.value = false
  }
}

function actionLabel(evaluation: Evaluation) {
  return props.isStaff && !props.archived && evaluation.status === 'manual_review' ? '人工复核' : '详情'
}
function openEvaluation(evaluation: Evaluation) {
  void router.push({ path: `/experiments/evaluations/${evaluation.id}`, query: { experimentId: props.experimentId } })
}
function openResolve(appeal: Appeal) {
  resolveForm.value = { appealId: appeal.id, response: '', regrade: false, targetReleaseId: '' }
  resolveError.value = ''
  resolveOpen.value = true
}
async function submitResolve() {
  const { appealId, response, regrade, targetReleaseId } = resolveForm.value
  if (!response.trim()) {
    resolveError.value = '请填写处理意见。'
    return
  }
  resolveBusy.value = true
  try {
    const body: ExperimentResolveAppeal = { response: response.trim(), regrade, targetReleaseId: regrade ? (targetReleaseId.trim() || null) : null }
    const result = await experimentResolveAppeal({ path: { id: appealId }, headers: { 'Idempotency-Key': idempotencyKey() }, body })
    if (result.error) {
      diagnostic.value = diagnosticFromError(result.error, 'SUBMISSION_APPEAL_RESOLVE_FAILED', '处理申诉失败。')
      return
    }
    resolveOpen.value = false
    await loadAppeals()
    emit('resolved')
  } finally {
    resolveBusy.value = false
  }
}
</script>

<style scoped>
.submission-detail { display: grid; gap: var(--space-4); }
.submission-section { display: grid; gap: var(--space-2); }
.submission-section h3 { font: var(--md-sys-title-small); }
.section-header { display: flex; align-items: center; gap: var(--space-3); }
.section-header h3 { margin-right: auto; }
.submission-late { color: var(--md-sys-color-error); font-weight: 500; }
.submission-manifest, .submission-evaluations, .submission-appeals { display: grid; gap: var(--space-2); list-style: none; }
.submission-manifest li, .submission-evaluations li { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
.appeal-item { display: grid; gap: var(--space-1); padding: var(--space-2); border: 1px solid var(--md-sys-color-outline-variant); border-radius: var(--md-sys-shape-medium); }
.appeal-head { display: flex; align-items: center; gap: var(--space-2); }
.appeal-request { font: var(--md-sys-body-medium); }
.appeal-response { font: var(--md-sys-body-small); color: var(--md-sys-color-on-surface-variant); }
.appeal-regrade { display: inline-flex; align-items: center; gap: var(--space-2); }
</style>