<template>
  <FormDialog :open="open" title="发布实验版本" :busy="busy" @close="emit('close')">
    <form :id="id" class="lw-form release-form" method="post" novalidate @submit.prevent="submit" @input="error = ''">
      <p class="lw-hint">发布后将固定本版的工作区、评分规则和开放时间。学生可自行创建作业。</p>
      <label class="lw-field" :for="`${id}-title`">
        <span class="lw-field-label">标题（必填）</span>
        <input :id="`${id}-title`" v-model.trim="form.title" class="text-input" name="title" autofocus required data-testid="release-title" />
      </label>
      <label class="lw-field" :for="`${id}-template`">
        <span class="lw-field-label">工作区模板版本（必选）</span>
        <select :id="`${id}-template`" v-model="form.templateVersionId" class="text-input" name="template" required data-testid="release-template">
          <option value="" disabled>{{ templateState.kind === 'loading' ? '加载中…' : '选择实验环境' }}</option>
          <option v-for="version in choices" :key="version.id" :value="version.id">{{ templateVersionLabel(version) }} · {{ version.resources.map(r => r.name).join('、') }}</option>
        </select>
      </label>
      <DiagnosticBanner v-if="templateState.kind === 'error'" :diagnostic="templateState.diagnostic" @retry="loadTemplates" />
      <div v-else-if="!choices.length && templateState.kind !== 'loading'" class="lw-actions">
        <p class="lw-form-error" role="status">没有可用模板。请联系管理员发布带容器的工作区模板。</p>
        <button type="button" class="text-button" @click="loadTemplates">刷新模板</button>
      </div>
      <p v-if="requiredParams.length" class="lw-hint">学生启动时需填写模板参数：{{ requiredParams.join('、') }}。请在实验说明写明取值。</p>
      <label class="lw-field" :for="`${id}-grader`">
        <span class="lw-field-label">评分镜像（必选）</span>
        <select :id="`${id}-grader`" v-model="form.image" name="image" class="text-input" required data-testid="release-grader-image" @change="selectGrader">
          <option value="" disabled>选择评分镜像</option>
          <option v-for="image in graders" :key="image.imageId" :value="image.digest">{{ image.builtin === 'grader-reference' ? '参考评分器 · 两数之和' : '虚拟机探测' }} · {{ image.digest.slice(-12) }}</option>
          <option value="custom">自定义镜像和命令</option>
        </select>
      </label>
      <DiagnosticBanner v-if="imagesError" :diagnostic="imagesError" @retry="loadImages" />
      <div v-else-if="!loadingImages && !reference" class="lw-actions">
        <p class="lw-hint" role="status">暂无就绪的内置参考评分器。请联系管理员登记 grader-reference 并等待镜像就绪。</p>
        <button type="button" class="text-button" @click="loadImages">刷新镜像</button>
      </div>
      <fieldset v-if="isReference" class="options">
        <legend>提交源文件</legend>
        <label v-for="entry in ['main.cpp', 'main.c']" :key="entry">
          <input v-model="form.entry" type="radio" name="entry" :value="entry" :data-testid="`release-${entry}`" /> {{ entry === 'main.cpp' ? 'C++' : 'C' }} · {{ entry }}
        </label>
        <p class="lw-hint">从标准输入读取两个整数，输出它们的和。修改题目时请改用相应的自定义评分器。</p>
      </fieldset>
      <label class="lw-field" :for="`${id}-instructions`">
        <span class="lw-field-label">实验说明（必填）</span>
        <textarea :id="`${id}-instructions`" v-model="form.instructions" name="instructions" class="text-input" rows="3" required data-testid="release-instructions"></textarea>
      </label>
      <div class="option-grid">
        <label class="lw-field">
          <span class="lw-field-label">开放时间（{{ localZone }}）</span>
          <AppDateTimePicker v-model="form.opensAt" required data-testid="release-opens" />
        </label>
        <label class="lw-field">
          <span class="lw-field-label">截止时间</span>
          <AppDateTimePicker v-model="form.dueAt" required data-testid="release-due" />
        </label>
        <label class="lw-field">
          <span class="lw-field-label">迟交截止（可选）</span>
          <AppDateTimePicker v-model="form.lateUntil" data-testid="release-late" />
        </label>
        <label class="lw-field">
          <span class="lw-field-label">评测次数上限（0 不限）</span>
          <input v-model.trim="form.evalLimit" name="limit" class="text-input" inputmode="numeric" data-testid="release-eval-limit" />
        </label>
        <label class="lw-field">
          <span class="lw-field-label">成绩可见性</span>
          <select v-model="form.gradeVisibility" name="visibility" class="text-input" data-testid="release-visibility">
            <option value="after_release">发布成绩后可见</option>
            <option value="immediate">评测完成后立即可见</option>
          </select>
        </label>
        <label v-if="courseId" class="lw-field">
          <span class="lw-field-label">作业模式</span>
          <select v-model="form.assignmentMode" class="text-input" name="mode" data-testid="release-mode">
            <option value="individual">个人</option><option value="group">小组</option>
          </select>
        </label>
      </div>
      <details :open="!isReference && !!form.image">
        <summary>高级评分设置</summary>
        <div class="lw-form">
          <p v-if="isReference" class="lw-hint">输入 {{ form.entry }}，结果 result.json。修改命令或路径请改用自定义镜像。</p>
          <label v-if="form.image === 'custom'" class="lw-field">
            <span class="lw-field-label">评分镜像完整地址（含 @sha256 摘要）</span>
            <input v-model.trim="form.customImage" name="digest" class="text-input lw-mono" spellcheck="false" data-testid="release-custom-image" />
          </label>
          <p v-else class="lw-mono lw-hint">{{ form.image }}</p>
          <template v-if="!isReference">
            <label class="lw-field">
              <span class="lw-field-label">评分模板</span>
              <select v-model="form.graderTemplate" name="graderTemplate" class="text-input" data-testid="release-grader-template">
                <option v-for="(label, key) in GRADER_TEMPLATE_LABEL" :key="key" :value="key">{{ label }}</option>
              </select>
            </label>
            <label class="lw-field">
              <span class="lw-field-label">评分命令（每行一个参数）</span>
              <textarea v-model="form.argv" name="argv" class="text-input lw-mono" rows="3" spellcheck="false" data-testid="release-grader-argv"></textarea>
            </label>
            <label class="lw-field">
              <span class="lw-field-label">输入文件的相对路径（每行一个）</span>
              <textarea v-model="form.inputs" name="inputs" class="text-input lw-mono" rows="2" spellcheck="false" data-testid="release-grader-inputs"></textarea>
            </label>
            <label class="lw-field">
              <span class="lw-field-label">结果文件的相对路径</span>
              <input v-model.trim="form.resultPath" name="resultPath" class="text-input lw-mono" data-testid="release-grader-result" />
            </label>
          </template>
          <div class="option-grid">
            <label class="lw-field"><span class="lw-field-label">CPU</span><input v-model.trim="form.cpu" class="text-input" name="cpu" data-testid="release-grader-cpu" /></label>
            <label class="lw-field"><span class="lw-field-label">内存</span><input v-model.trim="form.memory" class="text-input" name="memory" data-testid="release-grader-memory" /></label>
            <label class="lw-field"><span class="lw-field-label">超时（秒）</span><input v-model.trim="form.timeout" class="text-input" name="timeout" inputmode="numeric" data-testid="release-grader-timeout" /></label>
          </div>
        </div>
      </details>
      <fieldset class="options">
        <legend>人工评分项（可选）</legend>
        <p class="lw-hint">人工分计入总分。每项需填写唯一标识、名称和满分。</p>
        <div v-for="(item, index) in form.rubric" :key="index" class="rubric-row">
          <label class="lw-field">标识<input v-model.trim="item.id" class="text-input" name="rubric-id" :data-testid="`rubric-id-${index}`" /></label>
          <label class="lw-field">名称<input v-model.trim="item.label" class="text-input" name="rubric-label" :data-testid="`rubric-label-${index}`" /></label>
          <label class="lw-field">满分<input v-model.trim="item.max" class="text-input" name="max" inputmode="decimal" :data-testid="`rubric-max-${index}`" /></label>
          <button type="button" class="text-button small" :aria-label="`删除评分项 ${index + 1}`" :data-testid="`rubric-remove-${index}`" @click="form.rubric.splice(index, 1)">删除</button>
        </div>
        <button type="button" class="text-button small" data-testid="rubric-add" @click="form.rubric.push({ id: '', label: '', max: '' })">添加评分项</button>
      </fieldset>
      <label><input v-model="form.piEnabled" name="pi" type="checkbox" data-testid="release-pi" /> 允许学生使用 AI 助手</label>
      <p v-if="error" ref="summary" class="lw-form-error" tabindex="-1" role="alert" data-testid="release-error">{{ error }}</p>
      <DiagnosticBanner v-if="diagnostic" :diagnostic="diagnostic" :retryable="false" />
    </form>
    <template #actions>
      <button type="button" class="text-button" :disabled="busy" @click="emit('close')">取消</button>
      <button type="submit" :form="id" class="filled-button" :disabled="busy" data-testid="release-submit">发布</button>
    </template>
  </FormDialog>
</template>

<script setup lang="ts">
import { computed, nextTick, reactive, ref, useId, watch } from 'vue'
import { now, toCalendarDateTime } from '@internationalized/date'
import { listImages, listTemplates, type AssignmentMode, type ExperimentPublishRelease, type GradeVisibility, type GraderTemplate, type RubricItem } from '@labweaver/client-sdk'
import FormDialog from '@/components/common/FormDialog.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import AppDateTimePicker from '@/components/form/AppDateTimePicker.vue'
import { diagnosticFromError, type DiagnosticViewModel } from '@/types/async'
import { templateVersionLabel } from '@/utils/workspace'
import { GRADER_TEMPLATE_LABEL } from '../labels'
import { localZone, pathHint, pathsOf, scorePattern, toInstant, useCollection, validPaths } from '../teaching'

const props = defineProps<{ open: boolean; title: string; courseId?: string | null; busy?: boolean; diagnostic?: DiagnosticViewModel | null }>()
const emit = defineEmits<{ close: []; publish: [body: ExperimentPublishRelease] }>()
const id = useId()
const error = ref('')
const summary = ref<HTMLElement>()
const { items: templates, state: templateState, load: loadTemplates } = useCollection(cursor => listTemplates({ query: { limit: 200, cursor } }), 'RELEASE_TEMPLATES_FAILED', '工作区模板')
const digestPattern = /^\S+@sha256:[0-9a-f]{64}$/
const graders = ref<{ imageId: string; builtin: string; digest: string }[]>([])
const imagesError = ref<DiagnosticViewModel | null>(null)
const loadingImages = ref(false)
const reference = computed(() => graders.value.find(g => g.builtin === 'grader-reference'))
const isReference = computed(() => graders.value.some(g => g.digest === form.image && g.builtin === 'grader-reference'))
const choices = computed(() => templates.value.filter(template => {
  if (!template.resources.length) return false
  if (template.visibility === 'course' && template.ownerId !== props.courseId) return false
  return template.resources.some(r => r.kind === 'container')
}))
const selected = computed(() => choices.value.find(t => t.id === form.templateVersionId))
const requiredParams = computed(() => Object.entries(selected.value?.parameters ?? {}).filter(([, param]) => param.default == null).map(([name]) => name))
const example = '从标准输入读取两个整数，输出它们的和。请在工作区根目录保存并提交指定的源文件。'
function defaults() {
  const start = toCalendarDateTime(now(localZone))
  return {
    title: props.title, instructions: example, templateVersionId: '', assignmentMode: 'individual' as AssignmentMode,
    gradeVisibility: 'after_release' as GradeVisibility, evalLimit: '0', opensAt: start.toString().slice(0, 16),
    dueAt: start.add({ days: 7 }).toString().slice(0, 16), lateUntil: '', piEnabled: false, rubric: [] as RubricItem[],
    entry: 'main.cpp', image: '', customImage: '', cpu: '1', memory: '1Gi', timeout: '60', graderTemplate: 'io_cases' as GraderTemplate,
    argv: '', inputs: '', resultPath: 'result.json',
  }
}
const form = reactive(defaults())
async function loadImages() {
  loadingImages.value = true
  imagesError.value = null
  const result = await listImages({ query: { kind: 'container' } })
  loadingImages.value = false
  if (result.error) {
    imagesError.value = diagnosticFromError(result.error, 'RELEASE_IMAGES_FAILED', '加载内置评分器失败。')
    return
  }
  graders.value = result.data.items.flatMap(({ imageId, status, projectId, kind, source, digest }) => {
    if (status !== 'ready' || projectId != null || kind !== 'container' || !('builtin' in source) || !digest || !digestPattern.test(digest)) return []
    const builtin = source.builtin.name
    return builtin === 'grader-reference' || builtin === 'grader-templates' ? [{ imageId, builtin, digest }] : []
  })
  if (!form.image && reference.value) form.image = reference.value.digest
}
function selectGrader() {
  if (isReference.value) {
    if (!form.instructions) form.instructions = example
  } else {
    if (form.instructions === example) form.instructions = ''
    const custom = form.image === 'custom'
    form.graderTemplate = custom ? 'custom' : 'vm_probe'
    form.argv = custom ? '' : 'python3\n/opt/lw-probe.py'
  }
}
watch(choices, versions => {
  if (!versions.some(version => version.id === form.templateVersionId)) form.templateVersionId = versions.length === 1 ? versions[0].id : ''
})
watch(() => props.open, open => {
  if (!open) return
  Object.assign(form, defaults())
  error.value = ''
  graders.value = []
  void loadTemplates()
  void loadImages()
}, { immediate: true })
function invalid(message: string) {
  error.value = message
  void nextTick(() => summary.value?.focus())
}
function submit() {
  if (props.busy) return
  error.value = ''
  if (!form.title) return invalid('请填写标题。')
  if (!selected.value) return invalid('请选择工作区模板版本。')
  const image = form.image === 'custom' ? form.customImage : graders.value.find(g => g.digest === form.image)?.digest
  if (!image || !digestPattern.test(image)) return invalid('请选择就绪的评分器或填写带完整 @sha256 摘要的自定义镜像。')
  if (!form.instructions.trim()) return invalid('请填写实验说明。')
  const opensAt = toInstant(form.opensAt)
  const dueAt = toInstant(form.dueAt)
  const lateUntil = form.lateUntil ? toInstant(form.lateUntil) : null
  if (!opensAt || !dueAt || (form.lateUntil && !lateUntil)) return invalid('请核对开放、截止时间，避免夏令时跳过或重复的时刻。')
  if (opensAt >= dueAt || (lateUntil && lateUntil <= dueAt)) return invalid('开放时间须早于截止时间，迟交截止须晚于截止时间。')
  if (!/^\d+$/.test(form.evalLimit) || Number(form.evalLimit) > 1000) return invalid('评测次数上限须为 0 至 1000 的整数。')
  if (!/^\d+$/.test(form.timeout) || Number(form.timeout) < 1 || Number(form.timeout) > 86400 || !form.cpu || !form.memory) return invalid('请填写 CPU、内存和 1 至 86400 秒的超时。')
  const argv = isReference.value ? ['python3', '/opt/lw-grader.py', form.entry] : pathsOf(form.argv)
  const inputPaths = isReference.value ? [form.entry] : pathsOf(form.inputs)
  const resultPath = isReference.value ? 'result.json' : form.resultPath
  if (!argv.length || argv.length > 128) return invalid('请填写评分命令，最多 128 个参数。')
  if (!validPaths(inputPaths) || !validPaths([resultPath])) return invalid(`请检查评分器输入和结果文件。${pathHint}`)
  const rubric = form.rubric
  if (rubric.some(r => !r.id || !r.label || !scorePattern.test(r.max)) || new Set(rubric.map(r => r.id)).size !== rubric.length) return invalid('请填写完整的评分项：标识不可重复，满分为非负数，最多六位小数。')
  emit('publish', {
    title: form.title, instructions: form.instructions, materials: [], templateVersionId: selected.value.id,
    assignmentMode: form.assignmentMode, opensAt, dueAt, lateUntil, piEnabled: form.piEnabled, piModelSettings: null,
    grader: { image, argv, inputPaths, resultPath, resources: { cpu: form.cpu, memory: form.memory }, timeoutSeconds: Number(form.timeout) },
    rubric, gradeVisibility: form.gradeVisibility, evalLimit: Number(form.evalLimit), graderTemplate: isReference.value ? 'io_cases' : form.graderTemplate,
  })
}
</script>

<style scoped>
.release-form, .option-grid, .lw-form, .lw-field, .options, .text-input { min-inline-size: 0; }
.release-form, .lw-form { grid-template-columns: minmax(0, 1fr); }
.option-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 13rem), 1fr)); gap: var(--space-3); }
.options { display: grid; gap: var(--space-2); border: 1px solid var(--md-sys-color-outline-variant); border-radius: var(--md-sys-shape-medium); padding: var(--space-3); }
.rubric-row { display: grid; grid-template-columns: 1fr 1.5fr 1fr auto; gap: var(--space-2); align-items: end; }
summary { cursor: pointer; color: var(--md-sys-color-primary); padding-block: var(--space-2); }
@media (max-width: 30rem) { .rubric-row { grid-template-columns: 1fr 1fr; } }
</style>
