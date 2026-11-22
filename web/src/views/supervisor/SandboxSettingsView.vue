<template>
  <div class="sandbox-settings-view">
    <header class="page-header">
      <h1>运行规格</h1>
      <p>运行规格决定新会话的镜像、资源、能力（sudo、Docker、GPU）、节点分组、出网策略、时限和并发。保存前平台会校验镜像能力、出网策略和 GPU 是否可放置；修改会生成新版本，已经创建的会话保留创建时的规格快照。</p>
    </header>

    <div class="layout">
      <section class="md-card list-card" aria-labelledby="profiles-title">
        <div class="list-header">
          <h2 id="profiles-title">规格列表</h2>
          <button type="button" class="tonal-button small" @click="startCreate">新建规格</button>
        </div>
        <p v-if="deletedNotice" class="saved" role="status" data-testid="profile-deleted">{{ deletedNotice }}</p>
        <AsyncStateView :state="profiles" empty-text="还没有规格。" @retry="load">
          <template #success="{ data }">
            <ul class="profile-list">
              <li v-for="profile in data" :key="profile.name">
                <button type="button" class="profile-item" :class="{ active: editing === profile.name }" @click="startEdit(profile)">
                  <strong>{{ profile.name }}</strong>
                  <span>v{{ profile.revision }} · {{ profile.cpu }} CPU · {{ profile.memory }} · {{ DOCKER_MODE_LABEL[profile.dockerMode ?? 'none'] }}{{ profile.gpu ? ` · GPU ${profile.gpu.mode === 'exclusive' ? '独占' : '时间片'}` : '' }} · {{ profile.enabled ? '启用' : '停用' }}</span>
                </button>
              </li>
            </ul>
          </template>
        </AsyncStateView>
      </section>

      <section v-if="editing !== null" class="md-card form-card" aria-labelledby="profile-form-title">
        <h2 id="profile-form-title">{{ editing === '' ? '新建规格' : `编辑 ${editing}（当前版本 v${revision}）` }}</h2>
        <DiagnosticBanner v-if="optionsDiagnostic" :diagnostic="optionsDiagnostic" @retry="loadOptions" />
        <form class="profile-form" novalidate @submit.prevent="save">
          <label class="field">
            <span class="field-label">名称</span>
            <input v-model.trim="form.name" class="text-input mono" :disabled="editing !== ''" data-testid="profile-name" />
            <span v-if="errors.name" class="field-error" data-testid="error-name">{{ errors.name }}</span>
          </label>

          <label class="field">
            <span class="field-label">镜像（只列出可用的容器镜像）</span>
            <AppSelect v-model="form.imageId" aria-label="镜像" data-testid="profile-image">
              <option value="" disabled>选择镜像</option>
              <option v-for="image in images" :key="image.imageId" :value="image.imageId">{{ image.name }}</option>
            </AppSelect>
            <span v-if="selectedImage" class="badges" data-testid="profile-image-capabilities">
              <span v-for="badge in capabilityBadges(selectedImage)" :key="badge.label" class="badge" :class="{ 'badge--off': !badge.ok }">{{ badge.label }}</span>
            </span>
            <span v-if="errors.imageId" class="field-error" data-testid="error-imageId">{{ errors.imageId }}</span>
          </label>

          <div class="grid">
            <label class="field">
              <span class="field-label">CPU</span>
              <input v-model.trim="form.cpu" class="text-input mono" data-testid="profile-cpu" />
              <span v-if="errors.cpu" class="field-error" data-testid="error-cpu">{{ errors.cpu }}</span>
            </label>
            <label class="field">
              <span class="field-label">内存</span>
              <input v-model.trim="form.memory" class="text-input mono" data-testid="profile-memory" />
              <span v-if="errors.memory" class="field-error" data-testid="error-memory">{{ errors.memory }}</span>
            </label>
            <label class="field">
              <span class="field-label">工作区磁盘（GiB）</span>
              <input v-model.trim="form.diskGiB" class="text-input" inputmode="numeric" data-testid="profile-disk" />
              <span class="field-hint">节点本地卷，写满时报“No space left on device”。</span>
              <span v-if="errors.diskGiB" class="field-error" data-testid="error-diskGiB">{{ errors.diskGiB }}</span>
            </label>
          </div>

          <label class="checkbox">
            <input v-model="form.sudo" type="checkbox" data-testid="profile-sudo" />
            <span>允许 sudo（要求镜像自检报告 sudo 可用）</span>
          </label>
          <span v-if="errors.sudo" class="field-error" data-testid="error-sudo">{{ errors.sudo }}</span>

          <div class="grid">
            <label class="field">
              <span class="field-label">Docker</span>
              <AppSelect v-model="form.dockerMode" aria-label="Docker 模式" data-testid="profile-docker">
                <option value="none">{{ DOCKER_MODE_LABEL.none }}</option>
                <option value="rootless">{{ DOCKER_MODE_LABEL.rootless }}</option>
                <option value="privileged" disabled>{{ DOCKER_MODE_LABEL.privileged }}</option>
              </AppSelect>
              <span class="field-hint">特权 Docker 在本平台不可用：用户命名空间内的特权 Pod 无法为嵌套容器创建 cgroup。需要特权请使用 VM。</span>
              <span v-if="errors.dockerMode" class="field-error" data-testid="error-dockerMode">{{ errors.dockerMode }}</span>
            </label>
            <label class="field">
              <span class="field-label">节点分组</span>
              <AppSelect v-model="form.nodeGroup" aria-label="节点分组" data-testid="profile-node-group">
                <option value="">不限分组</option>
                <option v-for="group in nodeGroups" :key="group.name" :value="group.name">{{ group.name }}（{{ group.nodes.length }} 个节点）</option>
              </AppSelect>
              <span v-if="errors.nodeGroup" class="field-error" data-testid="error-nodeGroup">{{ errors.nodeGroup }}</span>
            </label>
            <label class="field">
              <span class="field-label">出网策略</span>
              <AppSelect v-model="form.egressPolicy" aria-label="出网策略" data-testid="profile-egress">
                <option value="" disabled>选择出网策略</option>
                <option v-for="policy in egressPolicies" :key="policy.name" :value="policy.name">{{ policy.name }}（{{ MODE_LABEL[policy.mode] }}）</option>
              </AppSelect>
              <span v-if="errors.egressPolicy" class="field-error" data-testid="error-egressPolicy">{{ errors.egressPolicy }}</span>
            </label>
          </div>

          <fieldset class="field">
            <legend class="field-label">GPU</legend>
            <div class="checks">
              <label class="checkbox">
                <input v-model="form.gpuMode" type="radio" value="none" name="profile-gpu" data-testid="profile-gpu-none" />
                <span>不使用</span>
              </label>
              <label class="checkbox">
                <input v-model="form.gpuMode" type="radio" value="exclusive" name="profile-gpu" :disabled="exclusiveGroups.length === 0" data-testid="profile-gpu-exclusive" />
                <span>独占{{ exclusiveGroups.length ? `（${exclusiveGroups.join('、')}）` : '（所选分组没有可用节点）' }}</span>
              </label>
              <label class="checkbox">
                <input v-model="form.gpuMode" type="radio" value="time_slice" name="profile-gpu" :disabled="timeSliceGroups.length === 0" data-testid="profile-gpu-time-slice" />
                <span>时间片{{ timeSliceGroups.length ? `（${timeSliceGroups.join('、')}）` : '（所选分组没有可用节点）' }}</span>
              </label>
            </div>
            <label v-if="form.gpuMode === 'exclusive'" class="field gpu-count">
              <span class="field-label">独占 GPU 数量</span>
              <input v-model.trim="form.gpuCount" class="text-input" inputmode="numeric" data-testid="profile-gpu-count" />
              <span v-if="errors.gpuCount" class="field-error">{{ errors.gpuCount }}</span>
            </label>
            <span v-if="form.gpuMode === 'time_slice'" class="field-hint">时间片每个会话占用 1 份，没有显存隔离。</span>
            <span v-if="errors.gpuMode" class="field-error" data-testid="error-gpuMode">{{ errors.gpuMode }}</span>
          </fieldset>

          <div class="grid">
            <label class="field">
              <span class="field-label">单条命令时限上限（秒）</span>
              <input v-model.trim="form.maxTimeoutSeconds" class="text-input" inputmode="numeric" />
              <span v-if="errors.maxTimeoutSeconds" class="field-error">{{ errors.maxTimeoutSeconds }}</span>
            </label>
            <label class="field">
              <span class="field-label">每个用户的并发会话数</span>
              <input v-model.trim="form.maxActivePerSubject" class="text-input" inputmode="numeric" />
              <span v-if="errors.maxActivePerSubject" class="field-error">{{ errors.maxActivePerSubject }}</span>
            </label>
            <label class="field">
              <span class="field-label">空闲回收默认（秒）</span>
              <input v-model.trim="form.idleDefaultSeconds" class="text-input" inputmode="numeric" />
              <span v-if="errors.idleDefaultSeconds" class="field-error">{{ errors.idleDefaultSeconds }}</span>
            </label>
            <label class="field">
              <span class="field-label">空闲回收上限（秒）</span>
              <input v-model.trim="form.idleMaxSeconds" class="text-input" inputmode="numeric" />
              <span v-if="errors.idleMaxSeconds" class="field-error">{{ errors.idleMaxSeconds }}</span>
            </label>
            <label class="field">
              <span class="field-label">最长存活默认（秒）</span>
              <input v-model.trim="form.lifetimeDefaultSeconds" class="text-input" inputmode="numeric" />
              <span v-if="errors.lifetimeDefaultSeconds" class="field-error">{{ errors.lifetimeDefaultSeconds }}</span>
            </label>
            <label class="field">
              <span class="field-label">最长存活上限（秒）</span>
              <input v-model.trim="form.lifetimeMaxSeconds" class="text-input" inputmode="numeric" />
              <span v-if="errors.lifetimeMaxSeconds" class="field-error">{{ errors.lifetimeMaxSeconds }}</span>
            </label>
          </div>
          <label class="checkbox">
            <input v-model="form.enabled" type="checkbox" />
            <span>启用（停用后不能用此规格创建新会话，已有会话不受影响）</span>
          </label>
          <div class="form-actions">
            <button type="submit" class="filled-button" :disabled="saving || deleting" data-testid="profile-save">{{ saving ? '保存中…' : '保存' }}</button>
            <button type="button" class="text-button" @click="editing = null">取消</button>
            <button
              v-if="editing"
              type="button"
              class="outlined-button danger-button"
              :disabled="saving || deleting"
              data-testid="profile-delete"
              @click="confirmDelete = true"
            >
              {{ deleting ? '删除中…' : '删除规格' }}
            </button>
          </div>
          <DiagnosticBanner v-if="saveDiagnostic" :diagnostic="saveDiagnostic" />
          <div v-if="deleteFailure" class="delete-failure" data-testid="profile-delete-failure">
            <DiagnosticBanner :diagnostic="deleteFailure.diagnostic" />
            <ul v-if="deleteFailure.references.length" class="references" aria-label="仍在使用该规格的会话">
              <li v-for="reference in deleteFailure.references" :key="`${reference.field}:${reference.message}`"><code>{{ referenceLabel(reference) }}</code></li>
            </ul>
          </div>
          <p v-if="saved" class="saved" role="status">已保存为 v{{ revision }}。</p>
        </form>
      </section>
    </div>

    <ConfirmDialog
      :open="confirmDelete"
      :title="`删除规格 ${editing ?? ''}？`"
      description="删除后不能再用此规格创建会话，规格名称也不能再次使用。已有会话保留快照；仍有未删除的会话（含失败或删除中）时不能删除，页面会列出这些会话。"
      confirm-text="删除"
      severity="error"
      @confirm="removeProfile"
      @cancel="confirmDelete = false"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { createSandboxProfile, deleteSandboxProfile, listEgressPolicySummaries, listImages, listNodeGroups, listSandboxProfiles, updateSandboxProfile } from '@labweaver/client-sdk'
import type { EgressPolicySummary, Image, NodeGroup, SandboxProfile } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { diagnosticFromError, extractProblemDetails, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure, referenceLabel, type AdminFailure } from '@/utils/adminDiagnostics'
import { collectCursorPages } from '@/utils/cursorPagination'
import { MODE_LABEL } from '@/utils/egress'
import { idempotencyKey, ifMatch } from '@/utils/format'
import { capabilityBadges } from '@/utils/images'
import {
  DOCKER_MODE_LABEL,
  emptyProfileForm,
  gpuGroups,
  profileProblemErrors,
  profileToForm,
  validateProfileForm,
  type ProfileErrors,
  type ProfileForm,
} from '@/utils/sandboxProfile'

const profiles = ref<AsyncState<SandboxProfile[]>>({ kind: 'idle' })
/** Name of the profile being edited, '' for a new one, null when the form is closed. */
const editing = ref<string | null>(null)
const revision = ref(1)
const form = ref<ProfileForm>(emptyProfileForm())
const errors = ref<ProfileErrors>({})
const saving = ref(false)
const saved = ref(false)
const saveDiagnostic = ref<DiagnosticViewModel | null>(null)
const images = ref<Image[]>([])
const nodeGroups = ref<NodeGroup[]>([])
const egressPolicies = ref<EgressPolicySummary[]>([])
const optionsDiagnostic = ref<DiagnosticViewModel | null>(null)
/** Key of the save whose outcome is unknown, reused when the same profile is saved again. */
let pendingSave: { key: string; body: string } | null = null
const confirmDelete = ref(false)
const deleting = ref(false)
const deleteFailure = ref<AdminFailure | null>(null)
const deletedNotice = ref('')
/** Key of the delete whose outcome is unknown, reused when the same profile revision is deleted again. */
let pendingDelete: { key: string; target: string } | null = null

const selectedImage = computed(() => images.value.find((image) => image.imageId === form.value.imageId) ?? null)
const exclusiveGroups = computed(() => gpuGroups(nodeGroups.value, 'exclusive', form.value.nodeGroup))
const timeSliceGroups = computed(() => gpuGroups(nodeGroups.value, 'time_slice', form.value.nodeGroup))

// A GPU mode the chosen node group cannot provide falls back to none rather than staying silently unsatisfiable.
watch([exclusiveGroups, timeSliceGroups], () => {
  if (form.value.gpuMode === 'exclusive' && exclusiveGroups.value.length === 0 && nodeGroups.value.length > 0) form.value.gpuMode = 'none'
  if (form.value.gpuMode === 'time_slice' && timeSliceGroups.value.length === 0 && nodeGroups.value.length > 0) form.value.gpuMode = 'none'
})

async function load() {
  profiles.value = { kind: 'loading', message: '加载规格…' }
  try {
    const page = await collectCursorPages((cursor) => listSandboxProfiles({ query: { limit: 200, ...(cursor ? { cursor } : {}) } }))
    profiles.value = page.items.length > 0 ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    profiles.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'SANDBOX_PROFILES_LIST_FAILED', '加载规格失败。') }
  }
}

/** Ready container images, node groups and policies the form chooses from. */
async function loadOptions() {
  optionsDiagnostic.value = null
  const [imageResult, groupResult, policyResult] = await Promise.all([
    listImages({ query: { kind: 'container' } }),
    listNodeGroups(),
    listEgressPolicySummaries(),
  ])
  const failed = imageResult.error ?? groupResult.error ?? policyResult.error
  if (failed) optionsDiagnostic.value = diagnosticFromError(failed, 'PROFILE_OPTIONS_FAILED', '加载镜像、节点分组或出网策略失败，选项可能不完整。')
  if (!imageResult.error) images.value = imageResult.data.items.filter((image) => image.status === 'ready')
  if (!groupResult.error) nodeGroups.value = groupResult.data.items
  if (!policyResult.error) egressPolicies.value = policyResult.data.items
}

function reset() {
  errors.value = {}
  saved.value = false
  saveDiagnostic.value = null
  deleteFailure.value = null
  deletedNotice.value = ''
  pendingSave = null
  pendingDelete = null
}

function startCreate() {
  reset()
  editing.value = ''
  revision.value = 1
  form.value = emptyProfileForm()
}

function startEdit(profile: SandboxProfile) {
  reset()
  editing.value = profile.name
  revision.value = profile.revision
  form.value = profileToForm(profile)
}

/** Put a relayed Resource rejection on the field it is about; anything else goes to the banner. */
function showSaveFailure(error: unknown) {
  const failure = adminFailure(error, 'SANDBOX_PROFILE_SAVE_FAILED', '保存规格失败；表单内容已保留。')
  const problem = extractProblemDetails(error)
  const fields = problem ? profileProblemErrors(problem.diagnosticCode, problem.detail, form.value, failure.diagnostic.message) : null
  if (fields) errors.value = fields
  else saveDiagnostic.value = failure.diagnostic
}

async function save() {
  saved.value = false
  saveDiagnostic.value = null
  deleteFailure.value = null
  const validated = validateProfileForm(form.value, revision.value, selectedImage.value)
  if ('errors' in validated) {
    errors.value = validated.errors
    return
  }
  errors.value = {}
  const body = validated.profile
  const fingerprint = JSON.stringify(body)
  const key = pendingSave?.body === fingerprint ? pendingSave.key : idempotencyKey()
  pendingSave = { key, body: fingerprint }
  saving.value = true
  try {
    const result = editing.value
      ? await updateSandboxProfile({ path: { name: editing.value }, headers: { 'Idempotency-Key': key, 'If-Match': ifMatch(revision.value) }, body })
      : await createSandboxProfile({ headers: { 'Idempotency-Key': key }, body })
    if (result.error) {
      const status = extractProblemDetails(result.error)?.status
      if (typeof status === 'number' && status < 500) pendingSave = null
      showSaveFailure(result.error)
      return
    }
    pendingSave = null
    editing.value = result.data.name
    revision.value = result.data.revision
    form.value = profileToForm(result.data)
    saved.value = true
    await load()
  } finally {
    saving.value = false
  }
}

async function removeProfile() {
  confirmDelete.value = false
  const name = editing.value
  if (!name) return
  deleteFailure.value = null
  const target = `${name}@${revision.value}`
  const key = pendingDelete?.target === target ? pendingDelete.key : idempotencyKey()
  pendingDelete = { key, target }
  deleting.value = true
  try {
    const result = await deleteSandboxProfile({ path: { name }, headers: { 'Idempotency-Key': key, 'If-Match': ifMatch(revision.value) } })
    if (result.error) {
      const status = extractProblemDetails(result.error)?.status
      if (typeof status === 'number' && status < 500) pendingDelete = null
      deleteFailure.value = adminFailure(result.error, 'SANDBOX_PROFILE_DELETE_FAILED', '删除规格失败。')
      return
    }
    reset()
    editing.value = null
    deletedNotice.value = `规格 ${name} 已删除；已有会话保留创建时的规格快照。`
    await load()
  } finally {
    deleting.value = false
  }
}

void load()
void loadOptions()
</script>

<style scoped>
.sandbox-settings-view {
  display: grid;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}

.page-header h1 {
  font: var(--md-sys-headline-small);
}

.page-header p,
.field-hint,
.profile-item span {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}

.layout {
  display: grid;
  grid-template-columns: minmax(240px, 320px) 1fr;
  gap: var(--space-4);
  align-items: start;
}

@media (max-width: 900px) {
  .layout {
    grid-template-columns: 1fr;
  }
}

.list-card,
.form-card {
  display: grid;
  gap: var(--space-3);
  padding: var(--space-4);
}

.list-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.list-card h2,
.form-card h2 {
  font: var(--md-sys-title-medium);
}

.profile-list {
  display: grid;
  gap: var(--space-1);
  list-style: none;
}

.profile-item {
  display: grid;
  width: 100%;
  gap: 2px;
  padding: var(--space-2) var(--space-3);
  border: 1px solid transparent;
  border-radius: var(--md-sys-shape-small);
  background: transparent;
  text-align: start;
}

.profile-item.active,
.profile-item:hover {
  border-color: var(--md-sys-color-outline-variant);
  background: var(--md-sys-color-surface-container-low);
}

.profile-form {
  display: grid;
  gap: var(--space-3);
}

.grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
  gap: var(--space-3);
}

.field {
  display: grid;
  gap: var(--space-1);
  border: none;
}

.field-label {
  font: var(--md-sys-label-medium);
}

.field-error {
  color: var(--md-sys-color-error);
  font: var(--md-sys-body-small);
}

.checks,
.checkbox,
.badges {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}

.gpu-count {
  max-width: 200px;
}

.badge {
  padding: 0 var(--space-2);
  border-radius: var(--md-sys-shape-full);
  background: var(--md-sys-color-secondary-container);
  color: var(--md-sys-color-on-secondary-container);
  font: var(--md-sys-label-small);
}

.badge--off {
  background: var(--md-sys-color-surface-container-highest);
  color: var(--md-sys-color-on-surface-variant);
}

.mono {
  font-family: var(--md-sys-font-family-mono);
}

.form-actions {
  display: flex;
  gap: var(--space-2);
}

.form-actions .danger-button {
  margin-left: auto;
}

.delete-failure {
  display: grid;
  gap: var(--space-2);
}

.references {
  padding-left: var(--space-5);
  font: var(--md-sys-body-small);
}

.saved {
  color: var(--md-sys-color-on-surface-variant);
}
</style>
