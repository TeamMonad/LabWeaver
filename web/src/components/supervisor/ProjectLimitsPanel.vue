<template>
  <div class="project-limits-panel">
    <AsyncStateView :state="limits" @retry="load">
      <template #success="{ data }">
        <p class="hint" data-testid="limits-source">
          {{ data.isDefault ? '该项目当前使用部署默认配额。保存后改为项目专属配额。' : `项目专属配额（版本 ${data.revision}）。` }}
        </p>
        <form class="limits-form" novalidate @submit.prevent="save(data)">
          <div class="grid">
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
              <span class="field-label">GPU（块）</span>
              <input v-model.trim="form.gpu" class="text-input" inputmode="numeric" data-testid="limits-gpu" />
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
            <button type="submit" class="filled-button small" :disabled="saving" data-testid="limits-save">保存配额</button>
            <span v-if="saved" class="hint" role="status">已保存。</span>
          </div>
          <DiagnosticBanner v-if="failure" :diagnostic="failure" />
        </form>
      </template>
    </AsyncStateView>
  </div>
</template>

<script setup lang="ts">
import { ref, watch } from 'vue'
import { getAdminProjectLimits, putAdminProjectLimits } from '@labweaver/client-sdk'
import type { ProjectLimits } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { limitsToForm, validateLimitsForm, type LimitsErrors, type LimitsForm } from '@/utils/projectLimits'

const props = defineProps<{ projectId: string }>()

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
  limits.value = { kind: 'loading', message: '加载配额…' }
  failure.value = null
  saved.value = false
  errors.value = {}
  const result = await getAdminProjectLimits({ path: { projectId } })
  if (projectId !== props.projectId) return
  if (result.error) {
    limits.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'PROJECT_LIMITS_LOAD_FAILED', '加载项目配额失败。') }
    return
  }
  show(result.data)
}

async function save(current: ProjectLimits) {
  failure.value = null
  saved.value = false
  const result = validateLimitsForm(form.value, current.privilegedContainers)
  if ('errors' in result) {
    errors.value = result.errors
    return
  }
  errors.value = {}
  saving.value = true
  try {
    // Revision 0 means "still on deployment defaults"; the server answers 409 when it is stale.
    const answer = await putAdminProjectLimits({ path: { projectId: current.projectId }, headers: { 'If-Match': `"${current.revision}"` }, body: result.body })
    if (answer.error) {
      failure.value = adminFailure(answer.error, 'PROJECT_LIMITS_SAVE_FAILED', '保存配额失败；表单内容已保留。').diagnostic
      return
    }
    show(answer.data)
    saved.value = true
  } finally {
    saving.value = false
  }
}

watch(() => props.projectId, () => void load(), { immediate: true })
</script>

<style scoped>
.project-limits-panel,
.limits-form {
  display: grid;
  gap: var(--space-3);
}

.grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(180px, 1fr));
  gap: var(--space-3);
}

.field {
  display: grid;
  gap: var(--space-1);
}

.field-label {
  font: var(--md-sys-label-medium);
}

.field-error {
  color: var(--md-sys-color-error);
  font: var(--md-sys-body-small);
}

.hint {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}

.checkbox,
.actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}

.checkbox.disabled {
  color: var(--md-sys-color-on-surface-variant);
}

.mono {
  font-family: var(--md-sys-font-family-mono);
}
</style>
