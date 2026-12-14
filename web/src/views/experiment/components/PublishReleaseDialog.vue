<template>
  <FormDialog :open="open" title="发布实验版本" :busy="busy || verifying" @close="emit('close')">
    <form :id="id" class="lw-form release-form" method="post" novalidate :inert="busy || verifying" @submit.prevent="submit" @input="error = ''">
      <p class="lw-hint">发布后将固定本版的工作区、评分规则和开放时间。学生可自行创建作业。</p>
      <label class="lw-field" :for="`${id}-title`">
        <span class="lw-field-label">标题（必填）</span>
        <input :id="`${id}-title`" v-model.trim="form.title" class="text-input" name="title" autofocus required data-testid="release-title" />
      </label>
      <label class="lw-field" :for="`${id}-grader`">
        <span class="lw-field-label">受信评分器（必选）</span>
        <select :id="`${id}-grader`" v-model="form.image" name="image" class="text-input" required data-testid="release-grader-image">
          <option value="" disabled>{{ loadingImages ? '正在查询平台评分器…' : '选择评分器' }}</option>
          <option v-for="image in graders" :key="image.imageId" :value="image.digest">{{ image.xv6 ? 'xv6 RISC-V · 第一个用户程序' : '参考评分器 · 输入输出用例' }} · {{ image.digest.slice(-12) }}</option>
        </select>
      </label>
      <DiagnosticBanner v-if="imagesError" :diagnostic="imagesError" @retry="loadImages" />
      <div v-else-if="!loadingImages && !approved.some(g => !g.xv6)" class="lw-actions">
        <p class="lw-hint" role="status">暂无就绪的内置参考评分器。请联系管理员登记 grader-reference 并等待镜像就绪。</p>
        <button type="button" class="text-button" @click="loadImages">刷新镜像</button>
      </div>
      <label class="lw-field" :for="`${id}-template`">
        <span class="lw-field-label">工作区模板版本（必选）</span>
        <select :id="`${id}-template`" v-model="form.templateVersionId" class="text-input" name="template" required data-testid="release-template">
          <option value="" disabled>{{ templateState.kind === 'loading' ? '加载中…' : '选择实验环境' }}</option>
          <option v-for="version in choices" :key="version.id" :value="version.id">{{ templateVersionLabel(version) }} · {{ version.resources.map(r => r.name).join('、') }}</option>
        </select>
      </label>
      <DiagnosticBanner v-if="templateState.kind === 'error'" :diagnostic="templateState.diagnostic" @retry="loadTemplates" />
      <div v-else-if="!choices.length && templateState.kind !== 'loading' && !loadingImages && !imagesError" class="lw-actions">
        <p class="lw-form-error" role="status">没有匹配的可用模板。请确认工作区包含已就绪的容器镜像，且模板对本课程可用。</p>
        <button type="button" class="text-button" @click="loadTemplates(); loadImages()">刷新模板与镜像</button>
      </div>
      <p v-if="requiredParams.length" class="lw-hint">学生启动时需填写模板参数：{{ requiredParams.join('、') }}。请在实验说明写明取值。</p>
      <p v-if="grader?.xv6" class="lw-hint">固定提交 student.c，在 xv6 RISC-V 中运行测试。不要提交磁盘镜像或编译产物。</p>
      <template v-else-if="grader">
        <fieldset class="options">
          <legend>提交源文件（仅一个）</legend>
          <div class="lw-actions">
            <label v-for="(language, path) in languages" :key="path" class="choice">
              <input v-model="form.entry" type="radio" name="entry" :value="path" :data-testid="`release-${path}`" /> {{ language }} · {{ path }}
            </label>
          </div>
        </fieldset>
        <fieldset class="options">
          <legend>评分用例</legend>
          <label class="choice"><input v-model="form.privateCases" type="radio" name="cases" :value="false" data-testid="cases-default" /> 内置用例 · 两数之和</label>
          <label class="choice"><input v-model="form.privateCases" type="radio" name="cases" :value="true" data-testid="cases-private" /> 教师项目的私有用例</label>
          <p class="lw-hint">{{ form.entry === 'solution.py' ? 'Python 程序通过命令行参数接收输入，每项私有用例的 argv 必须以 python3、solution.py 开头。' : 'C 和 C++ 程序从标准输入读取数据，每项私有用例必须填写 stdin。' }}</p>
          <CaseArtifactPicker v-if="form.privateCases" :key="`${projectId}:${form.entry}`" ref="casePicker" :project-id="projectId" :expires-after="toInstant(form.lateUntil || form.dueAt)" />
        </fieldset>
      </template>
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
      <details v-if="grader" ref="gradingOptions">
        <summary>评分环境与资源</summary>
        <div class="lw-form">
          <p class="lw-mono lw-hint">{{ grader.digest }}</p>
          <p v-if="grader.xv6" class="lw-hint">xv6 评分环境固定为 2 核 CPU、2Gi 内存、180 秒。</p>
          <div v-else class="option-grid">
            <label class="lw-field"><span class="lw-field-label">CPU</span><input v-model.trim="form.cpu" class="text-input" name="cpu" data-testid="release-grader-cpu" /></label>
            <label class="lw-field"><span class="lw-field-label">内存</span><input v-model.trim="form.memory" class="text-input" name="memory" data-testid="release-grader-memory" /></label>
            <label class="lw-field" :for="`${id}-timeout`">
              <span class="lw-field-label">总超时（{{ minimumTimeout }}–86400 秒）</span>
              <input :id="`${id}-timeout`" ref="timeoutInput" v-model.trim="form.timeout" class="text-input" name="timeout" inputmode="numeric" required pattern="[0-9]+" :aria-invalid="!!timeoutError" :aria-describedby="timeoutError ? `${id}-timeout-hint ${id}-timeout-error` : `${id}-timeout-hint`" data-testid="release-grader-timeout" @input="timeoutError = ''" />
            </label>
          </div>
          <p v-if="!grader.xv6" :id="`${id}-timeout-hint`" class="lw-hint">总超时须覆盖每项用例的超时。{{ form.entry === 'solution.py' ? 'Python 单项默认 30 秒。' : 'C/C++ 编译需要 20 秒的超时额度。' }}</p>
          <p v-if="timeoutError" :id="`${id}-timeout-error`" class="lw-form-error" role="alert" data-testid="timeout-error">{{ timeoutError }}</p>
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
      <button type="button" class="text-button" :disabled="busy || verifying" @click="emit('close')">取消</button>
      <button type="submit" :form="id" class="filled-button" :disabled="busy || verifying" data-testid="release-submit">{{ verifying ? '核验产物中…' : busy ? '发布中…' : '发布' }}</button>
    </template>
  </FormDialog>
</template>

<script setup lang="ts">
import { computed, nextTick, reactive, ref, useId, watch } from 'vue'
import { now, toCalendarDateTime } from '@internationalized/date'
import { listImages, listTemplates, type AssignmentMode, type ExperimentPublishRelease, type GradeVisibility, type Image, type RubricItem, type TemplateVersion } from '@labweaver/client-sdk'
import FormDialog from '@/components/common/FormDialog.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import AppDateTimePicker from '@/components/form/AppDateTimePicker.vue'
import { diagnosticFromError, type DiagnosticViewModel } from '@/types/async'
import { imageMismatch, memberProfile, templateVersionLabel } from '@/utils/workspace'
import { validCpuQuantity, validMemoryQuantity } from '@/utils/quantity'
import { localZone, scorePattern, toInstant, useCollection } from '../teaching'
import CaseArtifactPicker from './CaseArtifactPicker.vue'

const props = defineProps<{ open: boolean; title: string; projectId: string; courseId?: string | null; busy?: boolean; diagnostic?: DiagnosticViewModel | null }>()
const emit = defineEmits<{ close: []; publish: [body: ExperimentPublishRelease] }>()
const id = useId()
const error = ref('')
const summary = ref<HTMLElement>()
const { items: templates, state: templateState, load: loadTemplates } = useCollection(cursor => listTemplates({ query: { limit: 200, cursor } }), 'RELEASE_TEMPLATES_FAILED', '工作区模板')
const digestPattern = /^\S+@sha256:[0-9a-f]{64}$/
const images = ref<Image[]>([])
const imagesError = ref<DiagnosticViewModel | null>(null)
const loadingImages = ref(false)
const verifying = ref(false)
const casePicker = ref<InstanceType<typeof CaseArtifactPicker>>()
const languages = { 'main.cpp': 'C++17', 'main.c': 'C17', 'solution.py': 'Python 3' }
const imageIndex = computed(() => new Map(images.value.map(image => [image.imageId, image])))
function builtin(image: Image) {
  return image.projectId == null && 'builtin' in image.source ? image.source.builtin.name : null
}
function templateKind(template: TemplateVersion) {
  if (template.visibility === 'course' && (!props.courseId || template.ownerId !== props.courseId)) return null
  if (template.visibility === 'project' && (props.courseId || template.ownerId !== props.projectId)) return null
  let kind: 'io' | 'xv6' | null = null
  for (const resource of template.resources) {
    if (resource.kind !== 'container') continue
    const profile = memberProfile(resource)
    if (!profile) return null
    const image = imageIndex.value.get(profile.imageId)
    if (!image || imageMismatch(profile, image)) return null
    if (image.projectId != null && (props.courseId || image.projectId !== props.projectId)) return null
    if (builtin(image)?.startsWith('grader-')) return null
    if (builtin(image) === 'xv6-lab') kind = 'xv6'
    else if (!kind) kind = 'io'
  }
  return kind
}
const suitable = computed(() => templates.value.map(template => ({ template, kind: templateKind(template) })))
const approved = computed(() => images.value.flatMap(image => {
  const name = builtin(image)
  if (!image.digest || !digestPattern.test(image.digest)) return []
  if (name !== 'grader-reference' && name !== 'grader-xv6') return []
  return [{ imageId: image.imageId, digest: image.digest, xv6: name === 'grader-xv6' }]
}))
const graders = computed(() => approved.value.filter(g => suitable.value.some(t => t.kind === (g.xv6 ? 'xv6' : 'io'))))
const grader = computed(() => graders.value.find(g => g.digest === form.image))
const choices = computed(() => suitable.value.filter(t => t.kind === (grader.value?.xv6 ? 'xv6' : 'io')).map(t => t.template))
const selected = computed(() => choices.value.find(t => t.id === form.templateVersionId))
const requiredParams = computed(() => Object.entries(selected.value?.parameters ?? {}).filter(([, param]) => param.default == null).map(([name]) => name))
const example = '从标准输入读取两个整数，输出它们的和。请在工作区根目录保存并提交指定的源文件。'
const pythonExample = '从命令行参数读取两个整数，输出它们的和。请在工作区根目录保存并提交 solution.py。'
const xv6Example = 'xv6 RISC-V：第一个用户程序。在终端进入 /workspace，运行 xv6-start 初始化。编辑 student.c，用 xv6 的 printf 或 write 输出一行 xv6-student: hello 并 exit(0)。运行 xv6-test 在 QEMU 中自测，只提交 student.c。'
function defaults() {
  const start = toCalendarDateTime(now(localZone))
  return {
    title: props.title, instructions: example, templateVersionId: '', assignmentMode: 'individual' as AssignmentMode,
    gradeVisibility: 'after_release' as GradeVisibility, evalLimit: '0', opensAt: start.toString().slice(0, 16),
    dueAt: start.add({ days: 7 }).toString().slice(0, 16), lateUntil: '', piEnabled: false, rubric: [] as RubricItem[],
    entry: 'main.cpp' as keyof typeof languages, image: '', privateCases: false, cpu: '1', memory: '1Gi', timeout: '60',
  }
}
const form = reactive(defaults())
const gradingOptions = ref<HTMLDetailsElement>()
const timeoutInput = ref<HTMLInputElement>()
const timeoutError = ref('')
const minimumTimeout = computed(() => form.entry === 'solution.py' ? (form.privateCases ? 1 : 30) : 20)
watch([minimumTimeout, () => form.image], () => { timeoutError.value = '' })
async function loadImages() {
  loadingImages.value = true
  imagesError.value = null
  const result = await listImages({ query: { kind: 'container' } })
  loadingImages.value = false
  if (result.error) {
    imagesError.value = diagnosticFromError(result.error, 'RELEASE_IMAGES_FAILED', '加载内置评分器失败。')
    return
  }
  images.value = result.data.items.filter(image => image.kind === 'container' && image.status === 'ready')
}
watch(graders, options => {
  if (!options.some(option => option.digest === form.image)) form.image = (options.find(g => !g.xv6) ?? options[0])?.digest ?? ''
})
watch(() => grader.value?.xv6, () => { form.privateCases = false })
const suggestedInstructions = computed(() => grader.value?.xv6 ? xv6Example : form.privateCases ? '' : form.entry === 'solution.py' ? pythonExample : example)
watch(suggestedInstructions, (suggested, previous) => {
  if (!form.instructions || form.instructions === previous) form.instructions = suggested
})
watch(choices, versions => {
  if (!versions.some(version => version.id === form.templateVersionId)) form.templateVersionId = versions.length === 1 ? versions[0].id : ''
})
watch(() => props.open, open => {
  if (!open) return
  Object.assign(form, defaults())
  error.value = ''
  images.value = []
  void loadTemplates()
  void loadImages()
}, { immediate: true })
function invalid(message: string) {
  error.value = message
  void nextTick(() => summary.value?.focus())
}
async function submit() {
  if (props.busy || verifying.value) return
  error.value = ''
  if (!form.title) return invalid('请填写标题。')
  if (loadingImages.value || imagesError.value || !grader.value) return invalid('请选择就绪的评分器。若列表为空，请联系管理员检查受信镜像。')
  if (!selected.value) return invalid('请选择与评分器匹配的工作区模板版本。')
  const { digest: image, xv6 } = grader.value
  if (!form.instructions.trim()) return invalid('请填写面向学生的实验说明，不要包含私有用例或答案。')
  const opensAt = toInstant(form.opensAt)
  const dueAt = toInstant(form.dueAt)
  const lateUntil = form.lateUntil ? toInstant(form.lateUntil) : null
  if (!opensAt || !dueAt || (form.lateUntil && !lateUntil)) return invalid('请核对开放、截止时间，避免夏令时跳过或重复的时刻。')
  if (opensAt >= dueAt || (lateUntil && lateUntil <= dueAt)) return invalid('开放时间须早于截止时间，迟交截止须晚于截止时间。')
  if (!/^\d+$/.test(form.evalLimit) || Number(form.evalLimit) > 1000) return invalid('评测次数上限须为 0 至 1000 的整数。')
  if (!xv6 && (!validCpuQuantity(form.cpu) || !validMemoryQuantity(form.memory))) return invalid('请填写有效的 CPU（如 1）和内存（如 1Gi）。')
  if (!xv6 && (!/^\d+$/.test(form.timeout) || Number(form.timeout) < minimumTimeout.value || Number(form.timeout) > 86400)) {
    timeoutError.value = `请填写 ${minimumTimeout.value} 至 86400 之间的整数秒。`
    if (gradingOptions.value) gradingOptions.value.open = true
    await nextTick()
    timeoutInput.value?.focus()
    return
  }
  const source = xv6 ? 'student.c' : form.entry
  const argv = xv6 ? ['python3', '/opt/lw-xv6-grader.py'] : ['python3', '/opt/lw-grader.py']
  if (!xv6 && source !== 'solution.py') argv.push(source)
  const rubric = form.rubric
  if (rubric.some(r => !r.id || !r.label || !scorePattern.test(r.max)) || new Set(rubric.map(r => r.id)).size !== rubric.length) return invalid('请填写完整的评分项：标识不可重复，满分为非负数，最多六位小数。')
  const body: ExperimentPublishRelease = {
    title: form.title, instructions: form.instructions, materials: [], templateVersionId: selected.value.id,
    assignmentMode: form.assignmentMode, opensAt, dueAt, lateUntil, piEnabled: form.piEnabled, piModelSettings: null,
    grader: { image, argv, inputPaths: [source], resultPath: 'result.json', resources: xv6 ? { cpu: '2', memory: '2Gi' } : { cpu: form.cpu, memory: form.memory }, timeoutSeconds: xv6 ? 180 : Number(form.timeout) },
    rubric, gradeVisibility: form.gradeVisibility, evalLimit: Number(form.evalLimit), graderTemplate: xv6 ? 'script_tests' : 'io_cases',
  }
  if (!xv6 && form.privateCases) {
    verifying.value = true
    try {
      const artifactId = await casePicker.value?.verify()
      if (!artifactId) return
      body.materials = [artifactId]
    } finally {
      verifying.value = false
      void nextTick(() => casePicker.value?.focusError())
    }
  }
  emit('publish', body)
}
</script>

<style scoped>
.release-form, .option-grid, .lw-form, .lw-field, .options, .text-input { min-inline-size: 0; }
.release-form, .lw-form { grid-template-columns: minmax(0, 1fr); }
.option-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 13rem), 1fr)); gap: var(--space-3); }
.options { display: grid; gap: var(--space-2); border: 1px solid var(--md-sys-color-outline-variant); border-radius: var(--md-sys-shape-medium); padding: var(--space-3); }
.rubric-row { display: grid; grid-template-columns: 1fr 1.5fr 1fr auto; gap: var(--space-2); align-items: end; }
.choice { display: inline-flex; align-items: center; gap: var(--space-2); min-block-size: 44px; cursor: pointer; }
.choice input { inline-size: 1.1em; block-size: 1.1em; accent-color: var(--md-sys-color-primary); }
summary { cursor: pointer; color: var(--md-sys-color-primary); padding-block: var(--space-2); }
@media (max-width: 30rem) { .rubric-row { grid-template-columns: 1fr 1fr; } }
</style>
