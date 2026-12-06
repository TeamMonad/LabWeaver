<template>
  <FormDialog :open="open" title="反馈与举报" :busy="sending" @close="close">
    <form id="feedback-form" class="lw-form" @submit.prevent="submit">
      <label class="lw-field">
        <span class="lw-field-label">类别</span>
        <AppSelect v-model="category" aria-label="类别" data-testid="feedback-category">
          <option v-for="(label, value) in CATEGORY_LABEL" :key="value" :value="value">{{ label }}</option>
        </AppSelect>
      </label>
      <label class="lw-field">
        <span class="lw-field-label">内容</span>
        <textarea v-model="body" class="text-input" rows="6" maxlength="10000" required data-testid="feedback-body" />
      </label>
      <label class="feedback-check">
        <input v-model="includePage" type="checkbox" data-testid="feedback-include-page" />
        <span>附带当前页面地址<code v-if="includePage" class="lw-mono">{{ page }}</code></span>
      </label>
      <label class="lw-field">
        <span class="lw-field-label">相关资源 ID（可选）</span>
        <input v-model.trim="resourceRef" class="text-input" maxlength="512" data-testid="feedback-resource" />
      </label>
      <p class="lw-hint">不要填写密码、令牌或私钥。平台管理员处理后会通知你。</p>
      <DiagnosticBanner v-if="failure" :diagnostic="failure" />
    </form>
    <template #actions>
      <button type="button" class="text-button" :disabled="sending" @click="close">取消</button>
      <button type="submit" form="feedback-form" class="filled-button" :disabled="sending || !body.trim()" data-testid="feedback-submit">提交</button>
    </template>
  </FormDialog>
</template>

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { createFeedback } from '@labweaver/client-sdk'
import type { FeedbackCategory } from '@labweaver/client-sdk'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { diagnosticFromError, type DiagnosticViewModel } from '@/types/async'
import { idempotencyKey } from '@/utils/format'

const CATEGORY_LABEL: Record<FeedbackCategory, string> = { feedback: '意见反馈', report: '违规举报', personal_info: '个人信息问题' }

const props = defineProps<{ open: boolean }>()
const emit = defineEmits<{ close: []; sent: [] }>()

const route = useRoute()
const category = ref<FeedbackCategory>('feedback')
const body = ref('')
const includePage = ref(true)
const resourceRef = ref('')
const sending = ref(false)
const failure = ref<DiagnosticViewModel | null>(null)

const page = computed(() => route.fullPath)

/** The object the current detail page shows, if any. */
function currentResource(): string {
  const { resourceId, sandboxId } = route.params
  const value = resourceId ?? sandboxId
  return typeof value === 'string' ? value : ''
}

watch(() => props.open, (open) => {
  if (!open) return
  category.value = 'feedback'
  body.value = ''
  includePage.value = true
  resourceRef.value = currentResource()
  failure.value = null
})

function close() {
  if (!sending.value) emit('close')
}

async function submit() {
  if (!body.value.trim()) return
  sending.value = true
  failure.value = null
  try {
    const result = await createFeedback({
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: {
        category: category.value,
        body: body.value.trim(),
        page: includePage.value ? page.value : null,
        resourceRef: resourceRef.value || null,
      },
    })
    if (result.error) {
      failure.value = diagnosticFromError(result.error, 'FEEDBACK_SUBMIT_FAILED', '提交反馈失败。')
      return
    }
    emit('sent')
  } finally {
    sending.value = false
  }
}
</script>

<style scoped>
.feedback-check {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  font: var(--md-sys-body-medium);
}

.feedback-check code {
  margin-inline-start: var(--space-2);
  font: var(--md-sys-body-small);
}
</style>
