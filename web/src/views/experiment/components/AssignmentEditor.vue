<template>
  <div class="lw-form">
    <form class="lw-form-row" aria-label="选择资源和文件" @submit.prevent="readFile">
      <label class="lw-field lw-field--wide" :for="`${id}-resource`">
        <span class="lw-field-label">编辑与提交资源</span>
        <select :id="`${id}-resource`" v-model="resourceId" name="resource" class="text-input" :disabled="locked" data-testid="submit-resource">
          <option v-for="resource in resources" :key="resource.resourceId" :value="resource.resourceId">{{ resource.logicalName }}</option>
        </select>
      </label>
      <label class="lw-field lw-field--wide" :for="`${id}-path`">
        <span class="lw-field-label">工作区文件（相对路径）</span>
        <input :id="`${id}-path`" v-model.trim="path" name="path" :list="`${id}-files`" required class="text-input lw-mono" :disabled="locked" spellcheck="false" autocorrect="off" autocapitalize="none" data-testid="edit-path" />
        <datalist :id="`${id}-files`"><option v-for="file in inputs" :key="file" :value="file" /></datalist>
      </label>
      <button type="submit" class="outlined-button" :disabled="locked" data-testid="file-open">打开或新建</button>
    </form>
    <div v-if="inputs.length > 1" class="quick-files" role="group" aria-label="必需提交文件快捷打开">
      <span class="lw-hint">快捷打开：</span>
      <button
        v-for="file in inputs"
        :key="file"
        type="button"
        class="text-button small"
        :disabled="locked"
        @click="quickOpen(file)"
      >
        <code>{{ file }}</code>
      </button>
    </div>
    <p class="lw-hint">资源根目录为 /workspace。请先保存文件，再提交；提交只使用资源上已保存的内容。</p>
    <DiagnosticBanner v-if="fileDiagnostic" :diagnostic="fileDiagnostic" :retryable="false" />
    <p role="status">{{ fileMessage }}</p>
    <form v-if="opened && opened === path" class="lw-form" method="post" :aria-label="`编辑 ${opened}`" @submit.prevent="save">
      <label class="lw-field" :for="`${id}-text`">
        <span class="lw-field-label">{{ opened }} · {{ dirty ? '未保存' : sha ? '已保存' : '新文件' }}</span>
        <textarea :id="`${id}-text`" v-model="draft" name="text" :readonly="saving || submitting" class="text-input code" rows="14" spellcheck="false" autocorrect="off" autocapitalize="none" wrap="off" data-testid="file-text"></textarea>
      </label>
      <div class="lw-actions">
        <button type="submit" class="filled-button" :disabled="saving || submitting || (!dirty && !!sha)" data-testid="file-save">{{ saving ? '保存中…' : '保存文件' }}</button>
        <button v-if="dirty" type="button" class="text-button" :disabled="saving" @click="discardOpen = true">放弃更改并重新读取</button>
      </div>
    </form>
    <form class="lw-form submit" method="post" aria-labelledby="submit-title" @submit.prevent="submit">
      <h3 id="submit-title">提交作业</h3>
      <label class="lw-field-label" :for="`${id}-paths`">冻结文件的相对路径（每行一个）</label>
      <p :id="`${id}-hint`" class="lw-hint">评分器需要：{{ inputs.join('、') }}。提交成功冻结后会自动评测，{{ release.snapshot.evalLimit ? `上限 ${release.snapshot.evalLimit} 次` : '次数不限' }}。</p>
      <textarea :id="`${id}-paths`" v-model="paths" name="paths" required :aria-describedby="`${id}-hint`" class="text-input lw-mono" rows="2" spellcheck="false" autocorrect="off" autocapitalize="none" data-testid="submit-paths" @input="submitDiagnostic = null"></textarea>
      <DiagnosticBanner v-if="submitDiagnostic" :diagnostic="submitDiagnostic" :retryable="false" />
      <p v-if="dirty || (opened && !sha)" class="lw-hint">请先保存当前文件。</p>
      <div class="lw-actions">
        <button type="submit" class="filled-button" :disabled="locked || !!(opened && !sha)" data-testid="submit-confirm">{{ submitting ? '提交中…' : '提交作业并查看进度' }}</button>
      </div>
    </form>
    <ConfirmDialog :open="discardOpen" title="放弃未保存的内容？" description="当前编辑内容尚未写入资源，放弃后无法恢复。" confirm-text="放弃更改" severity="warning" @confirm="discard(true)" @cancel="discard(false)" />
  </div>
</template>
<script setup lang="ts">
import { computed, onScopeDispose, ref, useId, watch } from 'vue'
import { onBeforeRouteLeave, onBeforeRouteUpdate, useRouter, type NavigationGuard } from 'vue-router'
import { experimentSubmit, getResourceFiles, putResourceFile, type Assignment, type Release, type ResourceBinding } from '@labweaver/client-sdk'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { diagnosticFromError, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { idempotencyKey } from '@/utils/format'
import { pathHint, pathsOf, validPaths } from '../teaching'

const props = defineProps<{ resources: ResourceBinding[]; assignment: Assignment; release: Release }>()
const emit = defineEmits<{ 'resource-change': [resourceId: string] }>()
const router = useRouter()
const id = useId()
const inputs = props.release.snapshot.grader.inputPaths
const resourceId = ref(props.resources[0].resourceId)
const path = ref(inputs[0] ?? '')
const paths = ref(inputs.join('\n'))
const opened = ref('')
const draft = ref('')
const original = ref('')
const sha = ref('')
const fileMessage = ref('')
const fileDiagnostic = ref<DiagnosticViewModel | null>(null)
const submitDiagnostic = ref<DiagnosticViewModel | null>(null)
const reading = ref(false)
const saving = ref(false)
const submitting = ref(false)
const discardOpen = ref(false)
const dirty = computed(() => draft.value !== original.value)
const locked = computed(() => dirty.value || reading.value || saving.value || submitting.value)
let leave: ((value: boolean) => void) | undefined
let pendingSave: { key: string; text: string } | undefined
const protectDraft: NavigationGuard = (_to, _from, next) => {
  if (saving.value || submitting.value || leave) return next(false)
  if (!dirty.value) return next()
  discardOpen.value = true
  leave = confirmed => confirmed ? next() : next(false)
}
function discard(confirmed: boolean) {
  discardOpen.value = false
  if (leave) {
    leave(confirmed)
    leave = undefined
  } else if (confirmed) void readFile()
}
function beforeUnload(event: BeforeUnloadEvent) { event.preventDefault(); event.returnValue = true }
onBeforeRouteLeave(protectDraft)
onBeforeRouteUpdate(protectDraft)
watch(dirty, value => {
  if (value) window.addEventListener('beforeunload', beforeUnload)
  else window.removeEventListener('beforeunload', beforeUnload)
})
onScopeDispose(() => window.removeEventListener('beforeunload', beforeUnload))
async function readFile() {
  if (reading.value || saving.value || submitting.value) return
  const target = path.value
  opened.value = original.value = draft.value = sha.value = fileMessage.value = ''
  pendingSave = undefined
  fileDiagnostic.value = submitDiagnostic.value = null
  if (!validPaths([target])) {
    fileDiagnostic.value = makeDiagnostic('FILE_PATH_INVALID', pathHint)
    return
  }
  reading.value = true
  fileMessage.value = `正在读取 ${target}…`
  const result = await getResourceFiles({ path: { id: resourceId.value }, query: { path: target, view: 'text' } })
  reading.value = false
  fileMessage.value = ''
  if (result.error) {
    const diagnostic = diagnosticFromError(result.error, 'RESOURCE_FILE_FAILED', '读取文本失败。请检查路径或工作区状态。')
    if (diagnostic.status !== 404 || diagnostic.code !== 'not_found') {
      fileDiagnostic.value = diagnostic
      return
    }
    fileMessage.value = `未找到 ${target}，保存时将新建。`
  } else if ('text' in result.data && 'sha256' in result.data) {
    original.value = draft.value = result.data.text
    sha.value = result.data.sha256
  } else {
    fileDiagnostic.value = makeDiagnostic('RESOURCE_FILE_NOT_TEXT', '不是可编辑的文本文件。请选择源文件。')
    return
  }
  opened.value = target
}
async function save() {
  if (!opened.value || opened.value !== path.value || saving.value || submitting.value) return
  saving.value = true
  fileMessage.value = ''
  fileDiagnostic.value = null
  if (pendingSave?.text !== draft.value) pendingSave = { key: idempotencyKey(), text: draft.value }
  try {
    const result = await putResourceFile({
      path: { id: resourceId.value }, query: { path: opened.value },
      headers: { 'Idempotency-Key': pendingSave.key, ...(sha.value ? { 'If-Match': sha.value } : {}) },
      body: new Blob([draft.value], { type: 'application/octet-stream' }),
    })
    if (result.error) {
      const diagnostic = diagnosticFromError(result.error, 'RESOURCE_SAVE_FAILED', '保存失败，编辑内容已保留。')
      if (diagnostic.status === 409 || diagnostic.status === 412) diagnostic.nextStep = '文件可能已变化。请先复制你的编辑内容，再放弃更改并重新读取。'
      fileDiagnostic.value = diagnostic
      return
    }
    sha.value = result.data.sha256
    original.value = draft.value
    pendingSave = undefined
    fileMessage.value = `已保存 ${result.data.path} · ${result.data.size} 字节`
  } finally {
    saving.value = false
  }
}
async function submit() {
  if (locked.value || (opened.value && !sha.value)) return
  const files = pathsOf(paths.value)
  if (!validPaths(files) || inputs.some(input => !files.includes(input))) {
    submitDiagnostic.value = makeDiagnostic('SUBMISSION_PATH_INVALID', `请包含评分器需要的全部文件。${pathHint}`)
    return
  }
  submitting.value = true
  submitDiagnostic.value = null
  try {
    const result = await experimentSubmit({
      path: { id: props.release.experimentId }, headers: { 'Idempotency-Key': idempotencyKey() },
      body: { assignmentId: props.assignment.id, resourceId: resourceId.value, paths: files },
    })
    if (result.error) {
      submitDiagnostic.value = diagnosticFromError(result.error, 'EXPERIMENT_SUBMIT_FAILED', '提交失败，请检查提交窗口、路径和资源状态。')
      return
    }
    submitting.value = false
    await router.push({ path: `/experiments/experiments/${props.release.experimentId}`, query: { submission: result.data.objectId } })
  } finally {
    submitting.value = false
  }
}
function quickOpen(target: string) {
  if (locked.value) return
  path.value = target
  void readFile()
}
watch(draft, () => { if (dirty.value) fileMessage.value = '' })
watch(resourceId, (id) => {
  emit('resource-change', id)
  void readFile()
}, { immediate: true })
</script>
<style scoped>
.lw-form, .lw-field { min-inline-size: 0; grid-template-columns: minmax(0, 1fr); }
.lw-field--wide { min-inline-size: min(100%, 14rem); }
.code { font: 1rem/1.5 var(--md-sys-font-family-mono); tab-size: 4; }
.submit { border-block-start: 1px solid var(--md-sys-color-outline-variant); padding-block-start: var(--space-3); }
.quick-files { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1); }
</style>
