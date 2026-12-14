<template>
  <div class="project-limits-panel">
    <AsyncStateView :state="limits" @retry="load">
      <template #success="{ data }">
        <p class="hint" data-testid="limits-source">
          {{ data.isDefault ? '该项目当前使用部署默认配额。保存后改为项目专属配额。' : `项目专属配额（版本 ${data.revision}）。` }}
        </p>
        <p v-if="courseName" class="hint">
          下方是付款项目现有配额，不代表已批准的学生额度。即使不改数值，确认保存也会同时批准课程单学生上限。GPU 和特权能力不随审批授予。
        </p>
        <form class="limits-form" :aria-label="courseName ? '审批单学生上限' : '项目配额'" method="post" novalidate @submit.prevent="save(data)" @input="saved = false">
          <div class="grid" :inert="saving">
            <label class="field">
              <span class="field-label">CPU（核，或带 m 的毫核）</span>
              <input v-model.trim="form.cpu" class="text-input mono" data-testid="limits-cpu" />
              <span v-if="errors.cpu" class="field-error">{{ errors.cpu }}</span>
            </label>
            <label class="field">
              <span class="field-label">内存（如 8Gi）</span>
              <input v-model.trim="form.memory" class="text-input mono" data-testid="limits-memory" />
              <span v-if="errors.memory" class="field-error">{{ errors.memory }}</span>
            </label>
            <label class="field">
              <span class="field-label">存储（GiB）</span>
              <input v-model.trim="form.storageGiB" class="text-input" inputmode="numeric" data-testid="limits-storage" />
              <span v-if="errors.storageGiB" class="field-error">{{ errors.storageGiB }}</span>
            </label>
            <label class="field">
              <span class="field-label">{{ courseName ? '付款项目 GPU（不变）' : 'GPU（块）' }}</span>
              <input v-model.trim="form.gpu" class="text-input" inputmode="numeric" :readonly="!!courseName" data-testid="limits-gpu" />
              <span v-if="errors.gpu" class="field-error">{{ errors.gpu }}</span>
            </label>
            <label class="field">
              <span class="field-label">VM 数量</span>
              <input v-model.trim="form.vmCount" class="text-input" inputmode="numeric" data-testid="limits-vm" />
              <span v-if="errors.vmCount" class="field-error">{{ errors.vmCount }}</span>
            </label>
          </div>
          <label class="checkbox disabled">
            <input type="checkbox" :checked="data.privilegedContainers" disabled data-testid="limits-privileged" />
            <span>特权容器（当前平台不可用）</span>
          </label>
          <p class="hint">本平台不提供特权 Docker；需要内核或特权能力的实验请使用 VM。</p>
          <div class="actions">
            <button v-if="!blocked" type="submit" class="filled-button small" :disabled="saving" data-testid="limits-save">{{ saving ? '正在保存…' : courseName ? '核对变更并审批' : '保存配额' }}</button>
            <button v-if="failure && !saving" type="button" class="outlined-button small" data-testid="limits-reload" @click="load">放弃当前修改，重新读取配额</button>
            <span v-if="saved" class="hint" role="status">已保存。</span>
          </div>
          <DiagnosticBanner v-if="failure" :diagnostic="failure" :retryable="false" />
        </form>
      </template>
    </AsyncStateView>
    <ConfirmDialog
      :open="!!pending"
      title="保存付款项目配额并批准单学生上限？"
      :description="pending?.description ?? ''"
      cancel-text="返回，不修改"
      confirm-text="确认保存并批准"
      severity="warning"
      @cancel="pending = null"
      @confirm="confirm"
    />
  </div>
</template>
<script setup lang="ts">
import { onScopeDispose, ref, shallowRef, watch } from 'vue'
import { getAdminProjectLimits, putAdminProjectLimits } from '@labweaver/client-sdk'
import type { ProjectLimits, PutProjectLimits } from '@labweaver/client-sdk'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { ifMatch } from '@/utils/format'
import { adminFailure } from '@/utils/adminDiagnostics'
import { limitsToForm, validateLimitsForm, type LimitsErrors, type LimitsForm } from '@/utils/projectLimits'
const props = defineProps<{ projectId: string; courseName?: string }>()
const emit = defineEmits<{ saving: [value: boolean]; saved: [] }>()
const pending = shallowRef<{ current: ProjectLimits; body: PutProjectLimits; description: string } | null>(null)
const blocked = ref(false)
let generation = 0
onScopeDispose(() => { generation++ })
const limits = ref<AsyncState<ProjectLimits>>({ kind: 'idle' })
const form = ref<LimitsForm>({ cpu: '', memory: '', storageGiB: '', gpu: '', vmCount: '' })
const errors = ref<LimitsErrors>({})
const saving = ref(false)
const saved = ref(false)
const failure = ref<DiagnosticViewModel | null>(null)
function show(data: ProjectLimits) {
  limits.value = { kind: 'success', data }
  form.value = limitsToForm(data)
}
async function load() {
  const projectId = props.projectId
  const request = ++generation
  pending.value = null
  blocked.value = false
  saving.value = false
  limits.value = { kind: 'loading', message: '加载配额…' }
  failure.value = null
  saved.value = false
  errors.value = {}
  try {
    const result = await getAdminProjectLimits({ path: { projectId } })
    if (request !== generation) return
    if (result.error) throw result.error
    if (result.data.projectId !== projectId) {
      limits.value = { kind: 'error', diagnostic: makeDiagnostic('PROJECT_LIMITS_MISMATCH', '返回的配额不属于当前项目，请刷新后核对。') }
      return
    }
    show(result.data)
  } catch (error) {
    if (request === generation) limits.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'PROJECT_LIMITS_LOAD_FAILED', '加载项目配额失败。') }
  }
}
function save(current: ProjectLimits) {
  if (saving.value || pending.value || blocked.value || current.projectId !== props.projectId) return
  failure.value = null
  saved.value = false
  const result = validateLimitsForm(form.value, current.privilegedContainers)
  if ('errors' in result) {
    errors.value = result.errors
    return
  }
  errors.value = {}
  const { body } = result
  if (props.courseName !== undefined) {
    body.gpu = current.gpu
    pending.value = {
      current, body,
      description: `课程「${props.courseName}」· 付款项目版本 ${current.revision}。CPU ${current.cpu} → ${body.cpu}，内存 ${current.memory} → ${body.memory}，存储 ${current.storageGiB} → ${body.storageGiB} GiB，虚拟机 ${current.vmCount} → ${body.vmCount} 台。此次保存同时批准单学生上限，符合条件且无专属上限的学生项目将按此执行，已有预留也会重新核算。此操作不会提高课程池或上级池上限，也不保证环境能启动。`,
    }
    return
  }
  void persist(current, body)
}
function confirm() {
  const request = pending.value
  pending.value = null
  if (request && !saving.value && request.current.projectId === props.projectId) void persist(request.current, request.body)
}
async function persist(current: ProjectLimits, body: PutProjectLimits) {
  const request = generation
  saving.value = true
  emit('saving', true)
  try {
    const answer = await putAdminProjectLimits({ path: { projectId: current.projectId }, headers: { 'If-Match': ifMatch(current.revision) }, body })
    if (request !== generation) return
    if (answer.error) throw answer.error
    show(answer.data)
    saved.value = true
    emit('saved')
  } catch (error) {
    if (request !== generation) return
    const diagnostic = adminFailure(error, 'PROJECT_LIMITS_SAVE_FAILED', '无法确认保存结果。表单已保留，请先重新读取配额。').diagnostic
    if (diagnostic.code === 'organization_pool_exhausted') {
      diagnostic.message = '课程池或上级池无法覆盖学生项目所需额度，本次配额未保存。'
      diagnostic.nextStep = '请在资源池逐级核对课程、组织和平台上限与已分配量，或调整本次申请。'
    } else if (diagnostic.status === 409 || diagnostic.status === 412) {
      blocked.value = true
      diagnostic.nextStep = '版本或项目预留发生冲突。请先记录当前修改，重新读取配额并核对最新值；不会自动重试。'
    } else if (diagnostic.status === 403 || diagnostic.status === 404 || !diagnostic.status || diagnostic.status >= 500) {
      blocked.value = true
    }
    failure.value = diagnostic
  } finally {
    if (request === generation) {
      saving.value = false
      emit('saving', false)
    }
  }
}
watch(() => props.projectId, () => void load(), { immediate: true })
</script>
<style scoped>
.project-limits-panel, .limits-form { display: grid; gap: var(--space-3); }
.grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(min(100%, 180px), 1fr)); gap: var(--space-3); }
.field { display: grid; gap: var(--space-1); }
.field-label { font: var(--md-sys-label-medium); }
.field-error { color: var(--md-sys-color-error); font: var(--md-sys-body-small); }
.hint { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.checkbox, .actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}
.checkbox.disabled { color: var(--md-sys-color-on-surface-variant); }
.mono { font-family: var(--md-sys-font-family-mono); }
</style>
