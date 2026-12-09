<template>
  <FormDialog :open="open" :title="title" :busy="submitting" data-testid="tpl-editor-dialog" @close="$emit('close')">
    <p class="hint">
      {{ family
        ? `为模板「${family.name}」发布一个新版本。模板族名称不可更改；工作区升级时选择这个新版本。`
        : '发布一个新模板。填写机器清单、依赖顺序、参数和共享目录；发布后立即出现在模板列表中，供符合条件的项目和工作区使用。' }}
    </p>
    <label class="tpl-editor-field">
      <span class="tpl-editor-label">模板定义（JSON）</span>
      <textarea
        v-model="text"
        class="text-input tpl-editor mono"
        rows="16"
        spellcheck="false"
        data-testid="tpl-editor-json"
      />
      <span v-if="clientError" class="tpl-editor-error" data-testid="tpl-editor-error">{{ clientError }}</span>
    </label>
    <DiagnosticBanner v-if="diagnostic" :diagnostic="diagnostic" />
    <div class="tpl-editor-actions">
      <button type="button" class="text-button" @click="$emit('close')">取消</button>
      <button type="button" class="filled-button" :disabled="submitting" data-testid="tpl-editor-submit" @click="submit">
        {{ family ? '发布新版本' : '发布模板' }}
      </button>
    </div>
  </FormDialog>
</template>
<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { createTemplate, createTemplateVersion } from '@labweaver/client-sdk'
import type { TemplateVersion } from '@labweaver/client-sdk'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import { type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { idempotencyKey } from '@/utils/format'
import { TEMPLATE_INPUT_STARTER, templateInputJson, validateTemplateInput } from '@/utils/workspace'
const props = defineProps<{ open: boolean; family: TemplateVersion | null }>()
const emit = defineEmits<{ close: []; published: [version: TemplateVersion] }>()
const text = ref(TEMPLATE_INPUT_STARTER)
const clientError = ref<string | null>(null)
const diagnostic = ref<DiagnosticViewModel | null>(null)
const submitting = ref(false)
const title = computed(() => (props.family ? `发布模板「${props.family.name}」的新版本` : '新建模板'))
watch(() => props.open, (open) => {
  if (!open) return
  clientError.value = null
  diagnostic.value = null
  text.value = props.family ? templateInputJson(props.family) : TEMPLATE_INPUT_STARTER
})
async function submit() {
  clientError.value = null
  diagnostic.value = null
  const validated = validateTemplateInput(text.value)
  if (!validated.ok) {
    clientError.value = validated.error
    return
  }
  submitting.value = true
  try {
    const result = props.family
      ? await createTemplateVersion({
        path: { id: props.family.id },
        headers: { 'Idempotency-Key': idempotencyKey() },
        body: validated.input,
      })
      : await createTemplate({ headers: { 'Idempotency-Key': idempotencyKey() }, body: validated.input })
    if (result.error) {
      diagnostic.value = adminFailure(result.error, 'TEMPLATE_PUBLISH_FAILED', '发布模板失败；编辑内容已保留。').diagnostic
      return
    }
    emit('published', result.data)
    emit('close')
  } finally {
    submitting.value = false
  }
}
</script>
<style scoped>
.hint { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.tpl-editor-field { display: grid; gap: var(--space-1); }
.tpl-editor-label { font: var(--md-sys-label-medium); }
.tpl-editor { min-height: 280px; resize: vertical; }
.mono { font-family: var(--md-sys-font-family-mono); font-size: var(--md-sys-body-small); }
.tpl-editor-error { color: var(--md-sys-color-error); font: var(--md-sys-body-small); }
.tpl-editor-actions { display: flex; justify-content: flex-end; gap: var(--space-2); }
</style>