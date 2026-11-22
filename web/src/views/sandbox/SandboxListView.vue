<template>
  <div class="sandbox-list-view">
    <header class="page-header">
      <h1>Sandbox 会话</h1>
      <p>在当前项目中创建一个隔离的容器会话，上传文件、运行命令、使用终端并发布产物。会话能用的软件、sudo、Docker、GPU 和出网范围由所选规格决定。</p>
    </header>

    <section v-if="!canWrite" class="md-card create-card" aria-label="只读">
      <p v-if="isOrgAdmin(role)" class="form-note" data-testid="sandbox-readonly">你以组织管理员身份访问当前项目：可以查看会话，并在会话详情中运行命令、读写文件和使用终端，不能创建、续期或删除会话，也不能发布或删除产物。</p>
      <p v-else class="form-note" data-testid="sandbox-readonly">你在当前项目中是 viewer，只能查看会话和下载有权访问的文件，不能创建会话或运行命令。</p>
    </section>
    <section v-else class="md-card create-card" aria-labelledby="sandbox-create-title">
      <h2 id="sandbox-create-title">新建会话</h2>
      <AsyncStateView :state="profiles" empty-text="没有可用的规格。请联系平台管理员。" @retry="loadProfiles">
        <template #success="{ data }">
          <form class="create-form" @submit.prevent="submitCreate">
            <label class="field">
              <span class="field-label">规格</span>
              <AppSelect v-model="form.profile" aria-label="规格" data-testid="sandbox-profile">
                <option v-for="profile in data" :key="profile.name" :value="profile.name">{{ profile.name }}</option>
              </AppSelect>
            </label>
            <dl v-if="selectedProfile" class="profile-facts" data-testid="sandbox-profile-facts">
              <div><dt>CPU</dt><dd>{{ selectedProfile.cpu }}</dd></div>
              <div><dt>内存</dt><dd>{{ selectedProfile.memory }}</dd></div>
              <div><dt>磁盘</dt><dd>{{ selectedProfile.diskGiB }} GiB（/workspace 写满时报“No space left on device”）</dd></div>
              <div><dt>sudo</dt><dd>{{ selectedProfile.sudo ? '允许' : '不允许' }}</dd></div>
              <div><dt>Docker</dt><dd>{{ DOCKER_MODE_LABEL[selectedProfile.dockerMode ?? 'none'] }}</dd></div>
              <div><dt>GPU</dt><dd>{{ selectedProfile.gpu ? (selectedProfile.gpu.mode === 'exclusive' ? `独占 ×${selectedProfile.gpu.count}` : '时间片（无显存隔离）') : '无' }}</dd></div>
              <div><dt>出网策略</dt><dd><code>{{ selectedProfile.egressPolicy }}</code></dd></div>
              <div><dt>空闲回收</dt><dd>默认 {{ formatSeconds(selectedProfile.idleDefaultSeconds) }}，最长 {{ formatSeconds(selectedProfile.idleMaxSeconds) }}</dd></div>
              <div><dt>最长存活</dt><dd>默认 {{ formatSeconds(selectedProfile.lifetimeDefaultSeconds) }}，最长 {{ formatSeconds(selectedProfile.lifetimeMaxSeconds) }}</dd></div>
              <div><dt>单条命令上限</dt><dd>{{ formatSeconds(selectedProfile.maxTimeoutSeconds) }}</dd></div>
            </dl>
            <label class="field">
              <span class="field-label">空闲回收时间（秒，可选）</span>
              <input v-model.trim="form.idle" class="text-input" inputmode="numeric" :placeholder="selectedProfile ? String(selectedProfile.idleDefaultSeconds) : ''" data-testid="sandbox-idle" />
            </label>
            <label class="field">
              <span class="field-label">最长存活时间（秒，可选）</span>
              <input v-model.trim="form.lifetime" class="text-input" inputmode="numeric" :placeholder="selectedProfile ? String(selectedProfile.lifetimeDefaultSeconds) : ''" data-testid="sandbox-lifetime" />
            </label>
            <fieldset class="field env-editor" data-testid="sandbox-env">
              <legend class="field-label">环境变量（可选）</legend>
              <div v-for="(row, index) in envRows" :key="row.key" class="env-row" :data-testid="`env-row-${index}`">
                <input v-model.trim="row.name" class="text-input mono" placeholder="NAME" :aria-label="`第 ${index + 1} 个变量名`" :data-testid="`env-name-${index}`" />
                <input
                  v-model="row.value"
                  class="text-input mono"
                  :type="row.secret ? 'password' : 'text'"
                  autocomplete="off"
                  :placeholder="row.secret ? '密钥值（只写，不会再显示）' : '值'"
                  :aria-label="`第 ${index + 1} 个变量值`"
                  :data-testid="`env-value-${index}`"
                />
                <label class="checkbox">
                  <input v-model="row.secret" type="checkbox" :data-testid="`env-secret-${index}`" />
                  <span>密钥</span>
                </label>
                <button type="button" class="text-button small error" @click="envRows = envRows.filter((item) => item.key !== row.key)">删除</button>
                <span v-if="envErrors.rows[row.key]" class="form-error env-error" :data-testid="`env-error-${index}`">{{ envErrors.rows[row.key] }}</span>
              </div>
              <button type="button" class="outlined-button small add-env" data-testid="env-add" @click="envRows.push(envRow())">添加变量</button>
              <span class="form-note">密钥变量加密保存，只注入会话进程；之后只显示变量名，值不会再返回或写入日志。</span>
              <span v-if="envErrors.total" class="form-error">{{ envErrors.total }}</span>
            </fieldset>
            <p v-if="formError" class="form-error" role="alert">{{ formError }}</p>
            <div class="form-actions">
              <button type="submit" class="filled-button" :disabled="creating || !form.profile" data-testid="sandbox-create">
                {{ creating ? '提交中…' : retrying ? '重新提交' : '创建会话' }}
              </button>
            </div>
            <p v-if="retrying" class="form-note" data-testid="sandbox-create-pending">
              上次提交没有得到确认。再次提交同样的内容会沿用原来的请求，不会再创建一个会话。
            </p>
          </form>
        </template>
      </AsyncStateView>
      <DiagnosticBanner v-if="createDiagnostic" :diagnostic="createDiagnostic" />
    </section>

    <section class="list-section" aria-labelledby="sandbox-list-title">
      <div class="list-header">
        <h2 id="sandbox-list-title">会话列表</h2>
        <button type="button" class="text-button small" :disabled="sandboxes.kind === 'loading'" @click="loadSandboxes">刷新</button>
      </div>
      <AsyncStateView :state="sandboxes" empty-text="当前项目还没有 Sandbox 会话。" @retry="loadSandboxes">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="data" aria-label="Sandbox 会话" interactive @row-click="openSandbox">
            <template #sandboxId="{ row }">
              <RouterLink :to="detailLink(row)" @click.stop><code>{{ shortId(row.sandboxId) }}</code></RouterLink>
            </template>
            <template #status="{ row }">
              <GcpStatusPill :state="row.status" :label="SANDBOX_STATUS_LABEL[row.status as SandboxStatus]" size="sm" />
            </template>
            <template #profile="{ row }">{{ row.effectiveProfile.name }}</template>
            <template #idleExpiresAt="{ row }">{{ formatTimestamp(row.idleExpiresAt) }}</template>
            <template #maxExpiresAt="{ row }">{{ formatTimestamp(row.maxExpiresAt) }}</template>
            <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
          </DataTable>
          <div v-if="nextCursor" class="load-more">
            <button type="button" class="outlined-button small" :disabled="loadingMore" @click="loadMore">加载更多会话</button>
          </div>
          <DiagnosticBanner v-if="loadMoreDiagnostic" :diagnostic="loadMoreDiagnostic" @retry="loadMore" />
        </template>
      </AsyncStateView>
    </section>
  </div>
</template>

<script setup lang="ts">
import { computed, reactive, ref, watch } from 'vue'
import { RouterLink, useRouter } from 'vue-router'
import { createSandbox, listSandboxes, listSandboxProfiles } from '@labweaver/client-sdk'
import type { Sandbox, SandboxProfile, SandboxStatus } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { useAuth } from '@/composables/useAuth'
import { useProjects } from '@/composables/useProjects'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { collectCursorPages, readCursorPage } from '@/utils/cursorPagination'
import { formatTimestamp, shortId } from '@/utils/format'
import { actorIdFromProfile } from '@/utils/navigation'
import { canMutate, isOrgAdmin } from '@/utils/projectAccess'
import { SANDBOX_STATUS_LABEL, formatSeconds } from '@/utils/sandbox'
import { prepareSandboxCreate, readPendingCreate, settleSandboxCreate } from '@/utils/sandboxCommands'
import { envRow, validateEnvRows, type EnvErrors, type EnvRow } from '@/utils/sandboxEnv'
import { DOCKER_MODE_LABEL } from '@/utils/sandboxProfile'

const router = useRouter()
const auth = useAuth()
const projects = useProjects()
const projectId = computed(() => projects.selectedProjectId)
const actorId = computed(() => actorIdFromProfile(auth.user.value?.profile))
const role = computed(() => projects.selectedProject?.effectiveRole ?? null)
/** Creating sessions is Mutate; organization administrators and viewers get the read-only notice. */
const canWrite = computed(() => canMutate(role.value))

const profiles = ref<AsyncState<SandboxProfile[]>>({ kind: 'idle' })
const sandboxes = ref<AsyncState<Sandbox[]>>({ kind: 'idle' })
const nextCursor = ref<string | null>(null)
const loadingMore = ref(false)
const loadMoreDiagnostic = ref<DiagnosticViewModel | null>(null)
const seenCursors = new Set<string>()

const form = reactive({ profile: '', idle: '', lifetime: '' })
const formError = ref('')
const creating = ref(false)
const createDiagnostic = ref<DiagnosticViewModel | null>(null)
const retrying = ref(false)
const envRows = ref<EnvRow[]>([])
const envErrors = ref<EnvErrors>({ rows: {} })

const selectedProfile = computed(() => profiles.value.kind === 'success'
  ? profiles.value.data.find((profile) => profile.name === form.profile) ?? null
  : null)

const columns: DataTableColumn[] = [
  { key: 'sandboxId', title: '会话' },
  { key: 'status', title: '状态' },
  { key: 'profile', title: '规格' },
  { key: 'generation', title: '代次', align: 'end' },
  { key: 'idleExpiresAt', title: '空闲到期' },
  { key: 'maxExpiresAt', title: '最长到期' },
  { key: 'createdAt', title: '创建时间' },
]

async function loadProfiles() {
  profiles.value = { kind: 'loading', message: '加载规格…' }
  try {
    const page = await collectCursorPages((cursor) => listSandboxProfiles({ query: { limit: 200, ...(cursor ? { cursor } : {}) } }))
    const enabled = page.items.filter((profile) => profile.enabled)
    profiles.value = enabled.length > 0 ? { kind: 'success', data: enabled } : { kind: 'empty' }
    if (!enabled.some((profile) => profile.name === form.profile)) form.profile = enabled[0]?.name ?? ''
  } catch (error) {
    profiles.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'SANDBOX_PROFILES_LIST_FAILED', '加载规格失败。') }
  }
}

function pageOf(project: string, cursor: string | undefined) {
  return listSandboxes({ query: { projectId: project, limit: 50, ...(cursor ? { cursor } : {}) } })
}

let listGeneration = 0
async function loadSandboxes() {
  const generation = ++listGeneration
  const project = projectId.value
  if (!project) return
  seenCursors.clear()
  nextCursor.value = null
  loadMoreDiagnostic.value = null
  sandboxes.value = { kind: 'loading', message: '加载会话…' }
  try {
    const page = await readCursorPage((cursor) => pageOf(project, cursor), undefined, seenCursors)
    if (generation !== listGeneration) return
    nextCursor.value = page.nextCursor
    sandboxes.value = page.items.length > 0 ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    if (generation !== listGeneration) return
    sandboxes.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'SANDBOX_LIST_FAILED', '加载会话失败。') }
  }
}

async function loadMore() {
  const cursor = nextCursor.value
  const loaded = sandboxes.value
  const project = projectId.value
  if (!cursor || !project || loadingMore.value || loaded.kind !== 'success') return
  const generation = listGeneration
  loadingMore.value = true
  loadMoreDiagnostic.value = null
  try {
    const page = await readCursorPage((next) => pageOf(project, next), cursor, seenCursors)
    if (generation !== listGeneration) return
    nextCursor.value = page.nextCursor
    sandboxes.value = { kind: 'success', data: [...loaded.data, ...page.items] }
  } catch (error) {
    if (generation === listGeneration) loadMoreDiagnostic.value = diagnosticFromError(error, 'SANDBOX_LIST_MORE_FAILED', '加载更多会话失败。')
  } finally {
    loadingMore.value = false
  }
}

function parseSeconds(value: string, label: string, max: number | undefined): number | undefined | null {
  if (!value) return undefined
  if (!/^\d+$/.test(value) || Number(value) <= 0) {
    formError.value = `${label}必须是正整数秒。`
    return null
  }
  const seconds = Number(value)
  if (max !== undefined && seconds > max) {
    formError.value = `${label}不能超过所选规格的上限 ${max} 秒。`
    return null
  }
  return seconds
}

async function submitCreate() {
  const project = projectId.value
  const actor = actorId.value
  if (!project || !actor || creating.value) return
  formError.value = ''
  createDiagnostic.value = null
  const idle = parseSeconds(form.idle, '空闲回收时间', selectedProfile.value?.idleMaxSeconds)
  if (idle === null) return
  const lifetime = parseSeconds(form.lifetime, '最长存活时间', selectedProfile.value?.lifetimeMaxSeconds)
  if (lifetime === null) return
  const envResult = validateEnvRows(envRows.value)
  if ('errors' in envResult) {
    envErrors.value = envResult.errors
    return
  }
  envErrors.value = { rows: {} }
  const command = prepareSandboxCreate(actor, {
    projectId: project,
    profile: form.profile,
    ...(idle === undefined ? {} : { idleTimeoutSeconds: idle }),
    ...(lifetime === undefined ? {} : { maxLifetimeSeconds: lifetime }),
    ...(Object.keys(envResult.env).length > 0 ? { env: envResult.env } : {}),
    ...(Object.keys(envResult.secretEnv).length > 0 ? { secretEnv: envResult.secretEnv } : {}),
  })
  creating.value = true
  try {
    const result = await createSandbox({ headers: { 'Idempotency-Key': command.idempotencyKey }, body: command.body })
    settleSandboxCreate(actor, project, command.idempotencyKey, result.error)
    retrying.value = Boolean(readPendingCreate(actor, project))
    if (result.error) {
      createDiagnostic.value = diagnosticFromError(result.error, 'SANDBOX_CREATE_FAILED', '创建会话失败。')
      return
    }
    // Secret values leave the page with the request; nothing keeps them after a definite answer.
    if (!readPendingCreate(actor, project)) envRows.value = []
    await router.push(detailLink(result.data))
  } finally {
    creating.value = false
  }
}

function detailLink(sandbox: Pick<Sandbox, 'sandboxId' | 'projectId'>) {
  return { path: `/sandboxes/${sandbox.sandboxId}`, query: { projectId: sandbox.projectId } }
}

function openSandbox(row: Sandbox) {
  void router.push(detailLink(row))
}

watch([projectId, actorId], ([project, actor]) => {
  retrying.value = Boolean(project && actor && readPendingCreate(actor, project))
  if (project) void loadSandboxes()
}, { immediate: true })
watch(canWrite, (writable) => { if (writable && profiles.value.kind === 'idle') void loadProfiles() }, { immediate: true })
</script>

<style scoped>
.sandbox-list-view {
  display: grid;
  gap: var(--space-6);
  max-width: var(--content-max-width);
  margin: 0 auto;
}

.page-header h1 {
  font: var(--md-sys-headline-small);
}

.page-header p,
.form-note {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-medium);
}

.create-card {
  display: grid;
  gap: var(--space-4);
  padding: var(--space-5);
}

.create-card h2,
.list-header h2 {
  font: var(--md-sys-title-medium);
}

.create-form {
  display: grid;
  gap: var(--space-4);
  max-width: 640px;
}

.field {
  display: grid;
  gap: var(--space-1);
}

.field-label {
  font: var(--md-sys-label-large);
}

.profile-facts {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
  gap: var(--space-2) var(--space-4);
  font: var(--md-sys-body-small);
}

.profile-facts dt {
  color: var(--md-sys-color-on-surface-variant);
}

.form-error {
  color: var(--md-sys-color-error);
}

.form-actions,
.list-header,
.load-more {
  display: flex;
  align-items: center;
  gap: var(--space-3);
}

.list-header {
  justify-content: space-between;
  margin-bottom: var(--space-3);
}

.load-more {
  justify-content: center;
  margin-top: var(--space-3);
}

.env-editor {
  display: grid;
  gap: var(--space-2);
  border: none;
}

.env-row {
  display: grid;
  grid-template-columns: minmax(120px, 1fr) minmax(160px, 2fr) auto auto;
  align-items: center;
  gap: var(--space-2);
}

.env-error {
  grid-column: 1 / -1;
}

.add-env {
  justify-self: start;
}

.checkbox {
  display: flex;
  align-items: center;
  gap: var(--space-1);
}

.mono {
  font-family: var(--md-sys-font-family-mono);
}
</style>
