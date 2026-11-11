<template>
  <div class="sandbox-settings-view">
    <header class="page-header">
      <h1>Sandbox 规格</h1>
      <p>规格决定新会话的镜像、资源、时限和并发。修改会生成新的版本；已经创建的会话保留创建时的规格快照，不受影响。</p>
    </header>

    <div class="layout">
      <section class="md-card list-card" aria-labelledby="profiles-title">
        <div class="list-header">
          <h2 id="profiles-title">规格列表</h2>
          <button type="button" class="tonal-button small" @click="startCreate">新建规格</button>
        </div>
        <AsyncStateView :state="profiles" empty-text="还没有规格。" @retry="load">
          <template #success="{ data }">
            <ul class="profile-list">
              <li v-for="profile in data" :key="profile.name">
                <button type="button" class="profile-item" :class="{ active: editing === profile.name }" @click="startEdit(profile)">
                  <strong>{{ profile.name }}</strong>
                  <span>v{{ profile.revision }} · {{ profile.cpu }} CPU · {{ profile.memory }} · {{ profile.enabled ? '启用' : '停用' }}</span>
                </button>
              </li>
            </ul>
          </template>
        </AsyncStateView>
      </section>

      <section v-if="editing !== null" class="md-card form-card" aria-labelledby="profile-form-title">
        <h2 id="profile-form-title">{{ editing === '' ? '新建规格' : `编辑 ${editing}（当前版本 v${revision}）` }}</h2>
        <form class="profile-form" novalidate @submit.prevent="save">
          <label class="field">
            <span class="field-label">名称</span>
            <input v-model.trim="form.name" class="text-input" :disabled="editing !== ''" data-testid="profile-name" />
            <span v-if="errors.name" class="field-error">{{ errors.name }}</span>
          </label>
          <label class="field">
            <span class="field-label">镜像（固定摘要）</span>
            <input v-model.trim="form.imageDigest" class="text-input mono" placeholder="harbor.example/labweaver/python-data@sha256:…" data-testid="profile-image" />
            <span v-if="errors.imageDigest" class="field-error">{{ errors.imageDigest }}</span>
          </label>
          <div class="grid">
            <label class="field">
              <span class="field-label">CPU</span>
              <input v-model.trim="form.cpu" class="text-input" data-testid="profile-cpu" />
              <span v-if="errors.cpu" class="field-error">{{ errors.cpu }}</span>
            </label>
            <label class="field">
              <span class="field-label">内存</span>
              <input v-model.trim="form.memory" class="text-input" data-testid="profile-memory" />
              <span v-if="errors.memory" class="field-error">{{ errors.memory }}</span>
            </label>
            <label class="field">
              <span class="field-label">磁盘（GiB）</span>
              <input v-model.trim="form.diskGiB" class="text-input" inputmode="numeric" data-testid="profile-disk" />
              <span class="field-hint" data-testid="profile-disk-note">申请容量，非硬上限</span>
              <span v-if="errors.diskGiB" class="field-error">{{ errors.diskGiB }}</span>
            </label>
            <label class="field">
              <span class="field-label">运行时</span>
              <input v-model.trim="form.runtimeClass" class="text-input mono" readonly />
              <span v-if="errors.runtimeClass" class="field-error">{{ errors.runtimeClass }}</span>
            </label>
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
          <label class="field">
            <span class="field-label">额外出站地址（每行“CIDR 端口”，可留空）</span>
            <textarea v-model="form.egressExtra" class="text-input mono" rows="3" placeholder="49.52.27.63/32 11434" />
            <span class="field-hint">默认只允许 DNS 与公网 80/443。这里的例外只对使用此规格的会话生效。</span>
            <span v-if="errors.egressExtra" class="field-error">{{ errors.egressExtra }}</span>
          </label>
          <label class="checkbox">
            <input v-model="form.enabled" type="checkbox" />
            <span>启用（停用后不能用此规格创建新会话，已有会话不受影响）</span>
          </label>
          <p class="disk-note">磁盘大小是存储卷的申请容量，不是硬上限：共享存储不按会话强制限额，单个会话可能占满共享存储。</p>
          <div class="form-actions">
            <button type="submit" class="filled-button" :disabled="saving" data-testid="profile-save">{{ saving ? '保存中…' : '保存' }}</button>
            <button type="button" class="text-button" @click="editing = null">取消</button>
          </div>
          <DiagnosticBanner v-if="saveDiagnostic" :diagnostic="saveDiagnostic" />
          <p v-if="saved" class="saved" role="status">已保存为 v{{ revision }}。</p>
        </form>
      </section>
    </div>
  </div>
</template>

<script setup lang="ts">
import { ref } from 'vue'
import { createSandboxProfile, listSandboxProfiles, updateSandboxProfile } from '@labweaver/client-sdk'
import type { SandboxProfile } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { diagnosticFromError, extractProblemDetails, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { collectCursorPages } from '@/utils/cursorPagination'
import { idempotencyKey, ifMatch } from '@/utils/format'
import { emptyProfileForm, profileToForm, validateProfileForm, type ProfileErrors, type ProfileForm } from '@/utils/sandboxProfile'

const profiles = ref<AsyncState<SandboxProfile[]>>({ kind: 'idle' })
/** Name of the profile being edited, '' for a new one, null when the form is closed. */
const editing = ref<string | null>(null)
const revision = ref(1)
const form = ref<ProfileForm>(emptyProfileForm())
const errors = ref<ProfileErrors>({})
const saving = ref(false)
const saved = ref(false)
const saveDiagnostic = ref<DiagnosticViewModel | null>(null)
/** Key of the save whose outcome is unknown, reused when the same profile is saved again. */
let pendingSave: { key: string; body: string } | null = null

async function load() {
  profiles.value = { kind: 'loading', message: '加载规格…' }
  try {
    const page = await collectCursorPages((cursor) => listSandboxProfiles({ query: { limit: 200, ...(cursor ? { cursor } : {}) } }))
    profiles.value = page.items.length > 0 ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    profiles.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'SANDBOX_PROFILES_LIST_FAILED', '加载规格失败。') }
  }
}

function reset() {
  errors.value = {}
  saved.value = false
  saveDiagnostic.value = null
  pendingSave = null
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

async function save() {
  saved.value = false
  saveDiagnostic.value = null
  const validated = validateProfileForm(form.value, revision.value)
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
      // A revision conflict keeps the form as typed; reload the list to compare with the newer version.
      saveDiagnostic.value = diagnosticFromError(result.error, 'SANDBOX_PROFILE_SAVE_FAILED', '保存规格失败；表单内容已保留。')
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

void load()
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
}

.field-label {
  font: var(--md-sys-label-medium);
}

.field-error {
  color: var(--md-sys-color-error);
  font: var(--md-sys-body-small);
}

.checkbox {
  display: flex;
  align-items: center;
  gap: var(--space-2);
}

.mono {
  font-family: var(--md-sys-font-family-mono);
}

.disk-note {
  padding: var(--space-3);
  border-radius: var(--md-sys-shape-small);
  background: var(--md-sys-color-surface-container-low);
  font: var(--md-sys-body-small);
}

.form-actions {
  display: flex;
  gap: var(--space-2);
}

.saved {
  color: var(--md-sys-color-on-surface-variant);
}
</style>
