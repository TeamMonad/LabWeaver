<template>
  <FormDialog :open="open" title="发布 Release" :busy="busy" @close="emit('close')">
    <p class="lw-hint">Release 是实验的一次冻结快照：评分模板、评分项、可见性、评测次数上限和截止时间的组合。</p>
    <form class="lw-form release-form" novalidate @submit.prevent="submit">
      <div class="lw-form-row">
        <label class="lw-field lw-field--wide">
          <span class="lw-field-label">标题</span>
          <input v-model.trim="form.title" class="text-input" data-testid="release-title" />
        </label>
        <label class="lw-field">
          <span class="lw-field-label">环境模板版本 ID</span>
          <input v-model.trim="form.templateVersionId" class="text-input lw-mono" data-testid="release-template" />
        </label>
      </div>
      <span v-if="error" class="lw-form-error" data-testid="release-error">{{ error }}</span>

      <label class="lw-field lw-field--wide">
        <span class="lw-field-label">实验说明</span>
        <textarea v-model="form.instructions" class="text-input" rows="3" data-testid="release-instructions"></textarea>
      </label>

      <div class="lw-form-row">
        <label class="lw-field">
          <span class="lw-field-label">作业模式</span>
          <AppSelect v-model="form.assignmentMode" data-testid="release-mode">
            <option value="individual">个人</option>
            <option value="group">小组</option>
          </AppSelect>
        </label>
        <label class="lw-field">
          <span class="lw-field-label">评分模板</span>
          <AppSelect v-model="form.graderTemplate" data-testid="release-grader-template">
            <option value="io_cases">输入输出用例</option>
            <option value="script_tests">脚本测试</option>
            <option value="vm_probe">虚拟机探测</option>
            <option value="custom">自定义</option>
          </AppSelect>
        </label>
        <label class="lw-field">
          <span class="lw-field-label">成绩可见性</span>
          <AppSelect v-model="form.gradeVisibility" data-testid="release-visibility">
            <option value="after_release">发布成绩后可见</option>
            <option value="immediate">评测完成后立即可见</option>
          </AppSelect>
        </label>
        <label class="lw-field">
          <span class="lw-field-label">评测次数上限（0 不限）</span>
          <input v-model.trim="form.evalLimit" class="text-input" inputmode="numeric" data-testid="release-eval-limit" />
        </label>
      </div>

      <div class="lw-form-row">
        <label class="lw-field">
          <span class="lw-field-label">开放时间</span>
          <AppDateTimePicker v-model="form.opensAt" data-testid="release-opens" />
        </label>
        <label class="lw-field">
          <span class="lw-field-label">截止时间</span>
          <AppDateTimePicker v-model="form.dueAt" data-testid="release-due" />
        </label>
        <label class="lw-field">
          <span class="lw-field-label">迟交截止（可选）</span>
          <AppDateTimePicker v-model="form.lateUntil" data-testid="release-late" />
        </label>
      </div>

      <fieldset class="release-grader">
        <legend class="lw-field-label">评分器</legend>
        <div class="lw-form-row">
          <label class="lw-field lw-field--wide">
            <span class="lw-field-label">评分镜像</span>
            <input v-model.trim="form.graderImage" class="text-input lw-mono" data-testid="release-grader-image" />
          </label>
          <label class="lw-field">
            <span class="lw-field-label">CPU</span>
            <input v-model.trim="form.graderCpu" class="text-input" placeholder="1" data-testid="release-grader-cpu" />
          </label>
          <label class="lw-field">
            <span class="lw-field-label">内存</span>
            <input v-model.trim="form.graderMemory" class="text-input" placeholder="2Gi" data-testid="release-grader-memory" />
          </label>
          <label class="lw-field">
            <span class="lw-field-label">超时（秒）</span>
            <input v-model.trim="form.graderTimeout" class="text-input" inputmode="numeric" placeholder="300" data-testid="release-grader-timeout" />
          </label>
        </div>
        <label class="lw-field lw-field--wide">
          <span class="lw-field-label">评分命令（每行一个参数）</span>
          <textarea v-model="form.graderArgv" class="text-input lw-mono" rows="2" data-testid="release-grader-argv"></textarea>
        </label>
        <label class="lw-field lw-field--wide">
          <span class="lw-field-label">结果文件路径</span>
          <input v-model.trim="form.graderResultPath" class="text-input lw-mono" placeholder="/workspace/result.json" data-testid="release-grader-result" />
        </label>
      </fieldset>

      <fieldset class="release-rubric">
        <legend class="lw-field-label">人工评分项</legend>
        <p class="lw-hint">总分 = 自动分 + 人工分。每项填写标识、名称和满分。</p>
        <div v-for="(item, index) in form.rubric" :key="index" class="rubric-row">
          <input v-model.trim="item.id" class="text-input" placeholder="标识" :data-testid="`rubric-id-${index}`" />
          <input v-model.trim="item.label" class="text-input" placeholder="名称" :data-testid="`rubric-label-${index}`" />
          <input v-model.trim="item.max" class="text-input" placeholder="满分" inputmode="decimal" :data-testid="`rubric-max-${index}`" />
          <button type="button" class="text-button small" :data-testid="`rubric-remove-${index}`" @click="removeRubric(index)">删除</button>
        </div>
        <button type="button" class="text-button small" data-testid="rubric-add" @click="addRubric">添加评分项</button>
      </fieldset>

      <div class="lw-actions">
        <label class="release-pi">
          <input v-model="form.piEnabled" type="checkbox" data-testid="release-pi" />
          <span>允许学生使用 AI 助手</span>
        </label>
      </div>
    </form>
    <template #actions>
      <button type="button" class="text-button" @click="emit('close')">取消</button>
      <button type="button" class="filled-button" :disabled="busy" data-testid="release-submit" @click="submit">发布</button>
    </template>
  </FormDialog>
</template>

<script setup lang="ts">
import type { ExperimentPublishRelease } from '@labweaver/client-sdk'
import FormDialog from '@/components/common/FormDialog.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import AppDateTimePicker from '@/components/form/AppDateTimePicker.vue'
import { reactive, ref, watch } from 'vue'

interface RubricRow {
  id: string
  label: string
  max: string
}
interface ReleaseForm {
  title: string
  instructions: string
  templateVersionId: string
  assignmentMode: 'individual' | 'group'
  graderTemplate: 'io_cases' | 'script_tests' | 'vm_probe' | 'custom'
  gradeVisibility: 'after_release' | 'immediate'
  evalLimit: string
  opensAt: string
  dueAt: string
  lateUntil: string
  graderImage: string
  graderCpu: string
  graderMemory: string
  graderTimeout: string
  graderArgv: string
  graderResultPath: string
  piEnabled: boolean
  rubric: RubricRow[]
}

const props = defineProps<{ open: boolean; busy?: boolean }>()
const emit = defineEmits<{ close: []; publish: [body: ExperimentPublishRelease] }>()

function emptyForm(): ReleaseForm {
  return {
    title: '',
    instructions: '',
    templateVersionId: '',
    assignmentMode: 'individual',
    graderTemplate: 'custom',
    gradeVisibility: 'after_release',
    evalLimit: '0',
    opensAt: '',
    dueAt: '',
    lateUntil: '',
    graderImage: '',
    graderCpu: '1',
    graderMemory: '2Gi',
    graderTimeout: '300',
    graderArgv: '',
    graderResultPath: '/workspace/result.json',
    piEnabled: false,
    rubric: [],
  }
}
const form = reactive<ReleaseForm>(emptyForm())
const error = ref('')

watch(() => props.open, (open) => {
  if (open) {
    Object.assign(form, emptyForm())
    error.value = ''
  }
})

function addRubric() {
  form.rubric.push({ id: '', label: '', max: '' })
}
function removeRubric(index: number) {
  form.rubric.splice(index, 1)
}

function submit() {
  error.value = ''
  if (!form.title.trim()) {
    error.value = '请填写 Release 标题。'
    return
  }
  if (!form.templateVersionId.trim()) {
    error.value = '请填写环境模板版本 ID。'
    return
  }
  if (!form.graderImage.trim()) {
    error.value = '请填写评分镜像。'
    return
  }
  if (!form.opensAt || !form.dueAt) {
    error.value = '请填写开放时间和截止时间。'
    return
  }
  const rubric = form.rubric.filter((item) => item.id.trim() && item.label.trim() && item.max.trim())
  emit('publish', {
    title: form.title.trim(),
    instructions: form.instructions,
    materials: [],
    templateVersionId: form.templateVersionId.trim(),
    assignmentMode: form.assignmentMode,
    opensAt: form.opensAt,
    dueAt: form.dueAt,
    lateUntil: form.lateUntil || null,
    piEnabled: form.piEnabled,
    piModelSettings: null,
    grader: {
      image: form.graderImage.trim(),
      argv: form.graderArgv.split('\n').map((line) => line.trim()).filter(Boolean),
      resources: { cpu: form.graderCpu.trim() || '1', memory: form.graderMemory.trim() || '2Gi' },
      timeoutSeconds: Number(form.graderTimeout.trim() || 300),
      inputPaths: [],
      resultPath: form.graderResultPath.trim() || '/workspace/result.json',
    },
    rubric,
    gradeVisibility: form.gradeVisibility,
    evalLimit: Number(form.evalLimit.trim() || 0),
    graderTemplate: form.graderTemplate,
  })
}
</script>

<style scoped>
.release-form { display: grid; gap: var(--space-3); }
.release-grader, .release-rubric { display: grid; gap: var(--space-2); border: 1px solid var(--md-sys-color-outline-variant); border-radius: var(--md-sys-shape-medium); padding: var(--space-3); }
.rubric-row { display: grid; grid-template-columns: 1fr 1.5fr 0.8fr auto; gap: var(--space-2); align-items: center; }
.release-pi { display: inline-flex; align-items: center; gap: var(--space-2); }
</style>