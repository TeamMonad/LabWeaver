<template>
  <FormDialog open :title="family ? `发布「${family.name}」的新版本` : '新建模板'" :busy="submitting" data-testid="tpl-editor-dialog" @close="emit('close')">
    <form ref="form" class="editor" aria-label="模板定义" method="post" novalidate @submit.prevent="submit" @input="clearError" @change="clearError">
      <fieldset :disabled="submitting" class="editor">
        <legend>发布范围</legend>
        <div class="scope-fields">
          <label :for="`${id}-scope`">
            可见性
            <select
              :id="`${id}-scope`"
              v-model="visibility"
              class="text-input"
              name="scope"
              :disabled="!!family"
              :aria-invalid="invalid === 'scope'"
              :aria-describedby="invalid === 'scope' ? `${id}-error` : undefined"
              data-testid="tpl-scope"
            >
              <option v-if="projects.length" value="project">项目私有 · 仅本项目使用</option>
              <option v-if="admin" value="platform">平台 · 跨项目使用</option>
              <option
                v-if="courses.length || visibility === 'course'"
                value="course"
                :disabled="!courses.length"
              >
                {{ courses.length ? '课程 · 供实验使用' : '课程不可用，请重试或重新选择范围' }}
              </option>
            </select>
          </label>
          <label v-if="visibility === 'project'" :for="`${id}-project`">
            所属项目
            <select :id="`${id}-project`" v-model="project" class="text-input" name="project" :disabled="!!family" required data-testid="tpl-project">
              <option v-for="item in projects" :key="item.id" :value="item.id">{{ item.name }}</option>
            </select>
          </label>
          <label
            v-if="visibility === 'course' && courses.length"
            :for="`${id}-course`"
          >
            所属课程（限任课教师或平台管理员）
            <select
              :id="`${id}-course`"
              v-model="course"
              name="course"
              class="text-input"
              required
              :disabled="!!family || checkingCourses"
              :aria-invalid="invalid === 'course'"
              :aria-describedby="invalid === 'course' ? `${id}-error` : undefined"
              data-testid="tpl-course"
            >
              <option
                value=""
                disabled
              >
                请选择可发布的课程
              </option>
              <option
                v-for="item in courses"
                :key="item.id"
                :value="item.id"
              >
                {{ item.name }} {{ item.term }}
              </option>
            </select>
          </label>
        </div>
        <button v-if="!family && moreProjects" type="button" class="text-button small" :disabled="loadingMore" @click="emit('more')">加载更多项目</button>
        <DiagnosticBanner v-if="moreError" :diagnostic="moreError" @retry="emit('more')" />
        <p
          v-if="checkingCourses"
          role="status"
          class="hint"
        >
          正在核实任课权限…
        </p>
        <DiagnosticBanner
          v-else-if="courseError"
          :diagnostic="courseError"
          @retry="emit('reloadCourses')"
        />
        <p v-if="visibility !== 'project'" class="hint">为避免引用其他项目的私有资源，表单只列出平台镜像。</p>
        <p v-if="family" class="hint">由 {{ family.version }} 复制。名称和归属不可变；请使用未发布过的版本号。已有工作区不会自动升级。</p>
        <div class="modes" role="group" aria-label="编辑模式">
          <button type="button" :aria-pressed="!advanced" :class="advanced ? 'text-button' : 'tonal-button'" data-testid="tpl-basic" @click="showForm">常规表单</button>
          <button type="button" :aria-pressed="advanced" :class="advanced ? 'tonal-button' : 'text-button'" data-testid="tpl-advanced" @click="showJson">高级 JSON</button>
        </div>
        <template v-if="advanced">
          <label :for="`${id}-json`">模板定义（JSON）</label>
          <p :id="`${id}-hint`" class="hint">范围由上方控件指定。含参数、非容器成员或扩展设置的模板请在此编辑；不要写入密钥、口令等敏感内容。</p>
          <textarea
            :id="`${id}-json`"
            v-model="text"
            name="json"
            class="text-input code"
            rows="16"
            spellcheck="false"
            autocapitalize="none"
            autocorrect="off"
            :aria-invalid="invalid === 'json'"
            :aria-describedby="invalid === 'json' ? `${id}-hint ${id}-error` : `${id}-hint`"
            data-testid="tpl-editor-json"
          />
        </template>
        <TemplateMachineForm v-else ref="machines" v-model="draft" :family="!!family" :project-id="visibility === 'project' ? project : null" :error-id="`${id}-error`" :invalid="invalid" />
      </fieldset>
      <p v-if="clientError" :id="`${id}-error`" ref="errorSummary" class="error" role="alert" tabindex="-1" data-testid="tpl-editor-error">{{ clientError }}</p>
      <DiagnosticBanner v-if="diagnostic" :diagnostic="diagnostic" :retryable="false" />
      <div class="actions">
        <button type="button" class="text-button" :disabled="submitting" @click="emit('close')">取消</button>
        <button type="submit" class="filled-button" :disabled="submitting" data-testid="tpl-editor-submit">{{ submitting ? '正在发布…' : family ? '发布新版本' : '发布模板' }}</button>
      </div>
    </form>
  </FormDialog>
</template>
<script setup lang="ts">
import { computed, nextTick, onScopeDispose, ref, useId, watch } from 'vue'
import { createTemplate, createTemplateVersion, type Course, type PlatformProject, type TemplateVersion, type TemplateVisibility } from '@labweaver/client-sdk'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import type { DiagnosticViewModel } from '@/types/async'
import { adminFailure, referenceLabel } from '@/utils/adminDiagnostics'
import { idempotencyKey } from '@/utils/format'
import { draftFromTemplate, newTemplate, templateFromDraft, templateInputJson, validateTemplateDefinition, validateTemplateInput, type TemplateGroup } from '@/utils/workspace'
import TemplateMachineForm from './TemplateMachineForm.vue'

const props = defineProps<{
  family: TemplateVersion | null
  groups: TemplateGroup[]
  projects: PlatformProject[]
  selectedProject: string | null
  moreProjects: boolean
  loadingMore: boolean
  moreError: DiagnosticViewModel | null
  courses: Course[]
  admin: boolean
  checkingCourses: boolean
  courseError: DiagnosticViewModel | null
  verifyCourse: (id: string) => Promise<boolean>
}>()
const emit = defineEmits<{ close: []; more: []; published: [version: TemplateVersion]; reloadCourses: []; denied: [id: string] }>()
let disposed = false
onScopeDispose(() => { disposed = true })
const id = useId()
const form = ref<HTMLFormElement>()
const machines = ref<InstanceType<typeof TemplateMachineForm>>()
const errorSummary = ref<HTMLElement>()
const project = ref(props.family?.visibility === 'project' ? props.family.ownerId ?? null : props.projects.find((item) => item.id === props.selectedProject)?.id ?? props.projects[0]?.id ?? null)
const course = ref(props.family?.visibility === 'course' ? props.family.ownerId : '')
const visibility = ref<TemplateVisibility>(props.family ? (props.family.visibility ?? 'platform') : project.value ? 'project' : props.admin ? 'platform' : 'course')
const ownerId = computed(() => visibility.value === 'project' ? project.value : visibility.value === 'course' ? course.value : null)
const text = ref(props.family ? templateInputJson(props.family) : '')
const initial = props.family ? validateTemplateInput(text.value) : null
const basic = initial?.ok ? draftFromTemplate(initial.input) : null
const draft = ref(basic ?? newTemplate())
const advanced = ref(!!props.family && !basic)
const invalid = ref('')
const clientError = ref('')
const diagnostic = ref<DiagnosticViewModel | null>(null)
const submitting = ref(false)
// If neither representation changed, keep even unfinished fields and JSON formatting intact.
let lastText = basic ? text.value : null
let lastForm = basic ? JSON.stringify(templateFromDraft(basic)) : ''
function clearError() {
  clientError.value = ''
  invalid.value = ''
  diagnostic.value = null
}
async function fail(message: string, field = '') {
  invalid.value = field
  clientError.value = message
  await nextTick()
  const control = form.value?.elements.namedItem(field)
  if (control instanceof HTMLElement && !control.matches(':disabled')) control.focus()
  else errorSummary.value?.focus()
}
function showJson() {
  if (advanced.value) return
  const input = templateFromDraft(draft.value)
  const current = JSON.stringify(input)
  if (current !== lastForm) text.value = JSON.stringify(input, null, 2)
  lastText = text.value
  lastForm = current
  clearError()
  advanced.value = true
}
function showForm() {
  if (!advanced.value) return
  if (text.value !== lastText) {
    const parsed = validateTemplateInput(text.value)
    if (!parsed.ok) return fail(parsed.error, 'json')
    if (props.family && parsed.input.name !== props.family.name) return fail('新版本必须沿用模板原名。', 'json')
    const next = draftFromTemplate(parsed.input)
    if (!next) return fail('此定义不能无损转换为常规容器表单。请继续在高级 JSON 中编辑，内容已保留。', 'json')
    draft.value = next
    lastForm = JSON.stringify(templateFromDraft(next))
    lastText = text.value
  }
  clearError()
  advanced.value = false
}
function reportFailure(error: unknown) {
  const failure = adminFailure(error, 'TEMPLATE_PUBLISH_FAILED', '暂时无法确认发布结果，内容已保留。请先核对模板列表再重试。')
  if (visibility.value === 'course' && course.value && [403, 404].includes(failure.diagnostic.status ?? 0)) {
    emit('denied', course.value)
    return
  }
  if (failure.references.length) failure.diagnostic.nextStep = failure.references.map(referenceLabel).join('；')
  else if (failure.diagnostic.status === 409) failure.diagnostic.nextStep = '请检查同一范围内是否已有同名模板和版本，改用新的版本号。'
  else if (failure.diagnostic.status === 403) failure.diagnostic.nextStep = '请确认你有权在所选项目、课程或平台发布。输入已保留。'
  diagnostic.value = failure.diagnostic
}
watch(() => props.courses, () => {
  if (visibility.value === 'course' && course.value && !props.courses.some(item => item.id === course.value)) {
    course.value = ''
    void fail('无法确认原课程的发布权限。请重试并重新选择课程，或明确更改发布范围。', props.courses.length ? 'course' : 'scope')
  }
})
async function submit() {
  if (submitting.value) return
  clearError()
  if (visibility.value === 'platform' && !props.admin) return fail('只有平台管理员可以发布平台模板。', 'scope')
  if (visibility.value !== 'project' && props.checkingCourses) return fail('请等待发布权限核实完成。', 'scope')
  if (visibility.value === 'project' && !props.projects.some((item) => item.id === project.value)) return fail('请选择你有编辑权限的项目。', 'project')
  if (visibility.value === 'course' && !props.courses.some(item => item.id === course.value)) {
    return fail('请选择可发布的未归档课程。', props.courses.length ? 'course' : 'scope')
  }
  const issue = machines.value?.validate()
  if (issue) return fail(issue.message, issue.field)
  const result = advanced.value ? validateTemplateInput(text.value) : validateTemplateDefinition(templateFromDraft(draft.value))
  if (!result.ok) return fail(result.error, advanced.value ? 'json' : '')
  const input = result.input
  if (('visibility' in input && input.visibility !== visibility.value) || ('ownerId' in input && input.ownerId !== ownerId.value)) {
    return fail('JSON 的可见性或归属与上方选择不一致。请核对发布范围并移除冲突的 visibility 或 ownerId。', 'json')
  }
  if (props.family && props.family.name !== input.name) return fail('新版本必须沿用模板原名。', 'json')
  const group = props.groups.find(({ latest }) => latest.name === input.name && (latest.visibility ?? 'platform') === visibility.value && (latest.ownerId ?? null) === ownerId.value)
  if (group && !props.family) return fail('此范围已有同名模板，请修改名称或从列表选择「发布新版本」。', advanced.value ? 'json' : 'name')
  if (group?.versions.some((item) => item.version === input.version)) return fail('该版本已发布，请填写新版本号。', advanced.value ? 'json' : 'version')
  const body = { ...input, visibility: visibility.value, ownerId: ownerId.value }
  const headers = { 'Idempotency-Key': idempotencyKey() }
  submitting.value = true
  try {
    if (body.visibility === 'course' && (!body.ownerId || !await props.verifyCourse(body.ownerId))) {
      if (!disposed && !props.courseError) await fail('未能核实任课权限。请重新确认课程后再提交。', 'course')
      return
    }
    if (disposed) return
    const response = props.family ? await createTemplateVersion({ path: { id: props.family.id }, headers, body }) : await createTemplate({ headers, body })
    if (disposed) return
    if (response.error) return reportFailure(response.error)
    emit('published', response.data)
  } catch (error) {
    reportFailure(error)
  } finally {
    submitting.value = false
  }
}
</script>
<style scoped>
.editor, label { display: grid; gap: var(--space-3); min-inline-size: 0; border: 0; padding: 0; overflow-wrap: anywhere; }
legend { font: var(--md-sys-title-small); margin-block-end: var(--space-2); }
label { gap: var(--space-1); font: var(--md-sys-label-large); }
.hint { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.code { font-family: var(--md-sys-font-family-mono); min-block-size: 16rem; }
.scope-fields { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(12rem, 100%), 1fr)); gap: var(--space-3); }
.error { position: sticky; inset-block-end: 0; background: var(--md-sys-color-surface-container-high); color: var(--md-sys-color-error); padding-block: var(--space-2); }
.actions, .modes { display: flex; flex-wrap: wrap; gap: var(--space-2); }
.modes { border-block-start: 1px solid var(--md-sys-color-outline-variant); padding-block-start: var(--space-3); }
.actions { justify-content: end; }
.text-input { min-inline-size: 0; }
@media (pointer: coarse) { button, .text-input { min-block-size: 3rem; font-size: 1rem; } }
</style>
