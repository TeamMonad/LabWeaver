<template>
  <section class="md-card lw-card" :aria-labelledby="`${id}-title`">
    <div class="lw-actions">
      <h2 :id="`${id}-title`">{{ first ? '人工复核' : '调整评测得分' }}</h2>
      <button v-if="!editing" type="button" class="outlined-button small" data-testid="adjust-open" @click="editing = true">调整分数</button>
    </div>
    <template v-if="editing">
      <p v-if="first">请独立核实学生提交后填写得分、满分和依据。首次确认后不能更改满分，不计入额外人工评分项。</p>
      <p v-else class="lw-hint">填写调整后的评测得分，不含额外人工评分项。{{ maximum ? `本次评测满分为 ${maximum}。` : '满分以首次人工复核为准，不能更改。' }}</p>
      <p class="lw-hint">{{ visibilityText }}</p>
      <form class="lw-form" method="post" novalidate :aria-labelledby="`${id}-title`" @submit.prevent="review" @input="error = ''; failure = null">
        <div class="lw-form-row">
          <label class="lw-field" :for="`${id}-earned`">
            <span class="lw-field-label">得分（必填）</span>
            <input :id="`${id}-earned`" v-model.trim="earned" class="text-input" name="earned" required inputmode="decimal" :disabled="busy" data-testid="adjust-earned" />
          </label>
          <label v-if="first" class="lw-field" :for="`${id}-maximum`">
            <span class="lw-field-label">满分（必填）</span>
            <input :id="`${id}-maximum`" v-model.trim="max" class="text-input" name="max" required inputmode="decimal" :disabled="busy" data-testid="adjust-max" />
          </label>
        </div>
        <label class="lw-field" :for="`${id}-reason`">
          <span class="lw-field-label">{{ first ? '复核依据' : '调分理由' }}（必填）</span>
          <textarea :id="`${id}-reason`" v-model.trim="reason" class="text-input" name="reason" required rows="3" :disabled="busy" data-testid="adjust-reason"></textarea>
        </label>
        <p v-if="error" ref="summary" tabindex="-1" role="alert" class="lw-form-error" data-testid="adjust-error">{{ error }}</p>
        <DiagnosticBanner v-if="failure" :diagnostic="failure" :retryable="false" />
        <div class="lw-actions">
          <button type="submit" class="filled-button" :disabled="busy" data-testid="adjust-submit">{{ busy ? '保存中…' : first ? '确认复核分数' : '确认调整分数' }}</button>
          <button v-if="!first" type="button" class="text-button" :disabled="busy" @click="cancel">取消</button>
        </div>
      </form>
    </template>
    <ConfirmDialog :open="confirm" :title="first ? '提交首次人工成绩？' : '确认调整成绩？'" :description="`评测得分：${earned}${maximum ? ` / ${maximum}` : ''}。${visibilityText}`" confirm-text="保存成绩" @cancel="confirm = false" @confirm="save" />
  </section>
</template>
<script setup lang="ts">
import { computed, nextTick, ref, useId } from 'vue'
import { experimentAdjustGrade, type Evaluation } from '@labweaver/client-sdk'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { diagnosticFromError, type DiagnosticViewModel } from '@/types/async'
import { idempotencyKey } from '@/utils/format'
import { scorePattern } from '../teaching'

const props = defineProps<{ experimentId: string; evaluation: Evaluation; immediate: boolean }>()
const emit = defineEmits<{ saved: [message: string]; denied: [diagnostic: DiagnosticViewModel] }>()
const id = useId()
const first = computed(() => props.evaluation.status === 'manual_review')
const editing = ref(first.value)
const earned = ref('')
const max = ref('')
const reason = ref('')
const error = ref('')
const failure = ref<DiagnosticViewModel | null>(null)
const confirm = ref(false)
const busy = ref(false)
const summary = ref<HTMLElement>()
const visibilityText = computed(() => props.immediate ? '本版本成绩立即可见，保存后请核对成绩册。' : '保存后需由教师在成绩册发布或重新发布，学生才能看到新成绩。')
// The gradebook maximum includes extra rubric points. Never use that as the
// ceiling for the base score, or trust a manual-review attempt's raw result.
const maximum = computed(() => first.value ? max.value : props.evaluation.status === 'valid' ? props.evaluation.result?.score.max : undefined)
function decimalUnits(value: string) {
  const [integer, fraction = ''] = value.split('.')
  return BigInt(integer + fraction.padEnd(6, '0'))
}
function validScore(value: string) { return value.length <= 39 && scorePattern.test(value) }
function invalid(text: string) {
  error.value = text
  void nextTick(() => summary.value?.focus())
}
function review() {
  if (busy.value) return
  if (!validScore(earned.value)) return invalid('请填写非负得分，最多六位小数。')
  if (first.value && (!validScore(max.value) || decimalUnits(max.value) === 0n)) return invalid('请填写大于 0 的满分，最多六位小数。')
  if (maximum.value && decimalUnits(earned.value) > decimalUnits(maximum.value)) return invalid('得分不能超过满分。')
  if (!reason.value || new TextEncoder().encode(reason.value).length > 4000) return invalid('请填写复核依据或调分理由，最多 4000 字节。')
  confirm.value = true
}
function cancel() {
  editing.value = false
  earned.value = reason.value = error.value = ''
  failure.value = null
}
async function save() {
  if (!confirm.value || busy.value) return
  confirm.value = false
  busy.value = true
  failure.value = null
  try {
    const result = await experimentAdjustGrade({
      path: { id: props.experimentId, attemptId: props.evaluation.id },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { earned: earned.value, reason: reason.value, ...(first.value ? { max: max.value } : {}) },
    })
    if (result.error) {
      const diagnostic = diagnosticFromError(result.error, 'GRADE_ADJUSTMENT_FAILED', '成绩未保存，请核对得分范围和复核依据。')
      if (diagnostic.status === 403 || diagnostic.status === 404) emit('denied', diagnostic)
      else failure.value = diagnostic
      return
    }
    emit('saved', `评测得分已保存：${result.data.earned}。${visibilityText.value}`)
  } finally { busy.value = false }
}
</script>
<style scoped>
.lw-field { min-inline-size: 0; }
.lw-form-row .lw-field { flex: 1 1 11rem; }
h2 { margin-inline-end: auto; }
</style>
