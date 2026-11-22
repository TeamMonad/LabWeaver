<template>
  <div class="client-admin-view">
    <header class="page-header">
      <h1>应用接入</h1>
      <p>外部应用以自己的 OAuth 客户端调用 Sandbox。创建、修改、轮换和停用都在身份系统中异步完成，页面跟踪每个操作直到结束。停用后该应用的下一次请求即被拒绝；已创建的会话按原时限回收。</p>
    </header>

    <section class="md-card form-card" aria-labelledby="client-form-title">
      <h2 id="client-form-title">{{ editing ? `修改 ${editing.clientId}` : '新建接入' }}</h2>
      <form class="client-form" novalidate @submit.prevent="submit">
        <div class="grid">
          <label class="field">
            <span class="field-label">OAuth 客户端 ID</span>
            <input v-model.trim="form.clientId" class="text-input mono" :disabled="Boolean(editing)" data-testid="client-id" />
          </label>
          <label class="field">
            <span class="field-label">计费项目</span>
            <AppSelect v-model="form.billingProjectId" aria-label="计费项目" data-testid="client-billing">
              <option value="" disabled>选择项目</option>
              <option v-for="project in projectOptions" :key="project.id" :value="project.id">{{ project.name }}</option>
            </AppSelect>
          </label>
          <label class="field">
            <span class="field-label">默认集群</span>
            <AppSelect v-model="form.defaultClusterId" aria-label="默认集群" data-testid="client-cluster">
              <option value="" disabled>{{ clusters?.length === 0 ? '平台还没有登记集群' : '选择集群' }}</option>
              <option v-for="cluster in clusters ?? []" :key="cluster.id" :value="cluster.id" :data-testid="`client-cluster-${cluster.id}`">{{ cluster.name }}（{{ CLUSTER_STATUS_LABEL[cluster.status] }} · {{ shortId(cluster.id) }}）</option>
              <option v-if="clusters === null && form.defaultClusterId" :value="form.defaultClusterId">{{ shortId(form.defaultClusterId) }}</option>
              <option v-if="unregisteredCluster" :value="form.defaultClusterId" disabled data-testid="client-cluster-unregistered">{{ shortId(form.defaultClusterId) }}（未登记）</option>
            </AppSelect>
            <span v-if="clusters?.length === 0" class="hint" data-testid="client-clusters-empty">平台还没有登记集群，暂时不能创建接入；请先在部署中登记集群。</span>
            <span v-if="unregisteredCluster" class="hint">该接入原有的默认集群已不在平台登记列表中，请改选一个已登记的集群。</span>
          </label>
          <label class="field">
            <span class="field-label">最多同时运行的会话数</span>
            <input v-model.trim="form.maxActiveSandboxes" class="text-input" inputmode="numeric" />
          </label>
        </div>
        <label class="field">
          <span class="field-label">允许的租户（每行一个）</span>
          <textarea v-model="form.allowedTenants" class="text-input mono" rows="2" />
        </label>
        <fieldset class="field">
          <legend class="field-label">允许的规格</legend>
          <div class="checks">
            <label v-for="profile in profileChoices" :key="profile" class="checkbox">
              <input v-model="form.allowedProfiles" type="checkbox" :value="profile" />
              <span>{{ profileLabel(profile) }}</span>
            </label>
            <span v-if="profileChoices.length === 0" class="hint">没有可选规格。</span>
          </div>
        </fieldset>
        <label class="checkbox">
          <input v-model="form.canDelegateSubject" type="checkbox" />
          <span>允许代表终端用户调用（使用 X-Labweaver-Tenant / X-Labweaver-Subject）</span>
        </label>
        <label class="checkbox">
          <input v-model="form.enabled" type="checkbox" />
          <span>启用</span>
        </label>
        <p v-if="formError" class="form-error" role="alert">{{ formError }}</p>
        <div class="actions">
          <button type="submit" class="filled-button" :disabled="submitting" data-testid="client-submit">{{ editing ? '保存修改' : '创建接入' }}</button>
          <button v-if="editing" type="button" class="text-button" @click="startCreate">取消</button>
        </div>
        <DiagnosticBanner v-if="optionsDiagnostic" :diagnostic="optionsDiagnostic" :retryable="true" data-testid="client-options-failure" @retry="loadOptions" />
        <DiagnosticBanner v-if="submitDiagnostic" :diagnostic="submitDiagnostic" />
      </form>
    </section>

    <section
      v-if="credential"
      class="md-card credential-card"
      role="alert"
      aria-labelledby="credential-title"
      data-testid="client-credential"
    >
      <h2 id="credential-title">新的客户端密钥</h2>
      <p>客户端 <code>{{ credential.clientId }}</code>：</p>
      <p v-if="credential.secret" class="secret-line">
        <code class="credential-value" data-testid="client-secret">{{ credential.secret }}</code>
        <CopyButton :text="credential.secret" label="复制密钥" />
      </p>
      <p v-if="credential.file" class="secret-line">
        <span>平台服务器上的凭据文件：</span>
        <code class="credential-value">{{ credential.file }}</code>
        <CopyButton :text="credential.file" label="复制路径" />
      </p>
      <p v-if="!credential.secret" class="hint">平台没有返回密钥（只有发起操作的管理员第一次读取结果时才会返回）。</p>
      <p class="hint">密钥不会再次显示。请现在复制并安全地交给应用；关闭或刷新页面后无法再查看。轮换后旧密钥立即失效。</p>
      <button type="button" class="tonal-button small" @click="credential = null">我已保存，关闭</button>
    </section>

    <section v-if="creating" class="md-card form-card" aria-label="创建进度">
      <p>正在创建 <code>{{ creating.clientId }}</code>：</p>
      <OperationTracker :status-url="creating.statusUrl" label="创建" @done="onCreateDone" />
    </section>

    <section class="list-section" aria-labelledby="clients-title">
      <div class="list-header">
        <h2 id="clients-title">已接入应用</h2>
        <button type="button" class="text-button small" @click="load">刷新</button>
      </div>
      <AsyncStateView :state="clients" empty-text="还没有接入的应用。" @retry="load">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="data" aria-label="已接入应用">
            <template #clientId="{ row }"><code>{{ row.clientId }}</code></template>
            <template #enabled="{ row }">
              <GcpStatusPill :state="row.enabled ? 'active' : 'disabled'" :label="row.enabled ? '启用' : '停用'" size="sm" />
            </template>
            <template #billingProjectId="{ row }">{{ projectName(row.billingProjectId) }}</template>
            <template #allowedProfiles="{ row }">{{ row.allowedProfiles.map(profileLabel).join(', ') }}</template>
            <template #maxActiveSandboxes="{ row }">{{ row.maxActiveSandboxes ?? '—' }}</template>
            <template #actions="{ row }">
              <OperationTracker
                v-if="operations[row.consumerId]"
                :status-url="operations[row.consumerId].statusUrl"
                :label="operations[row.consumerId].label"
                @done="(snapshot) => onOperationDone(row, snapshot)"
              />
              <span v-else class="row-actions">
                <button type="button" class="text-button small" @click="startEdit(row)">修改</button>
                <button type="button" class="text-button small" @click="pending = { action: 'rotate', consumer: row }">轮换密钥</button>
                <button type="button" class="text-button small error" :disabled="!row.enabled" @click="pending = { action: 'disable', consumer: row }">停用</button>
              </span>
            </template>
          </DataTable>
          <div v-if="nextCursor" class="load-more">
            <button type="button" class="outlined-button small" @click="loadMore">加载更多</button>
          </div>
        </template>
      </AsyncStateView>
      <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" />
    </section>

    <ConfirmDialog
      :open="pending !== null"
      :title="pending?.action === 'rotate' ? '轮换客户端密钥？' : '停用该应用？'"
      :description="pending?.action === 'rotate'
        ? '轮换会生成新密钥并立即使旧密钥失效。应用必须改用新密钥才能继续调用。'
        : '停用后该应用的下一次请求即被拒绝；它已经创建的会话不会被立即删除，按原时限回收。'"
      :confirm-text="pending?.action === 'rotate' ? '轮换' : '停用'"
      severity="error"
      @confirm="runPending"
      @cancel="pending = null"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, reactive, ref, shallowRef } from 'vue'
import { createConsumer, disableConsumer, getConsumer, listClusters, listConsumers, listSandboxProfiles, rotateConsumer, updateConsumer } from '@labweaver/client-sdk'
import type { Cluster, ClusterStatus, Consumer, ConsumerSettings } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import CopyButton from '@/components/common/CopyButton.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import OperationTracker from '@/components/common/OperationTracker.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { useProjects } from '@/composables/useProjects'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { collectCursorPages, readCursorPage } from '@/utils/cursorPagination'
import { idempotencyKey, ifMatch, shortId } from '@/utils/format'
import { consumerCredentialOf } from '@/utils/consumerCredential'
import type { StatusSnapshot } from '@/utils/statusUrl'

interface ClientForm {
  clientId: string
  billingProjectId: string
  defaultClusterId: string
  maxActiveSandboxes: string
  allowedTenants: string
  allowedProfiles: string[]
  canDelegateSubject: boolean
  enabled: boolean
}

function emptyForm(): ClientForm {
  return { clientId: '', billingProjectId: '', defaultClusterId: '', maxActiveSandboxes: '20', allowedTenants: '', allowedProfiles: [], canDelegateSubject: false, enabled: true }
}

const projects = useProjects()
const clients = ref<AsyncState<Consumer[]>>({ kind: 'idle' })
const nextCursor = ref<string | null>(null)
/** Names of the profiles in the catalog; null until the catalog was read, so nothing is marked deleted by a failed read. */
const profileNames = ref<string[] | null>(null)
/** Registered clusters; null until the list was read, so nothing is marked unregistered by a failed read. */
const clusters = ref<Cluster[] | null>(null)
/** Failure reading the profile or cluster catalog; kept across form resets until a retry succeeds. */
const optionsDiagnostic = ref<DiagnosticViewModel | null>(null)

const CLUSTER_STATUS_LABEL: Record<ClusterStatus, string> = { ready: '就绪', unknown: '状态未知' }
const form = ref<ClientForm>(emptyForm())
const editing = shallowRef<Consumer | null>(null)
const formError = ref('')
const submitting = ref(false)
const submitDiagnostic = ref<DiagnosticViewModel | null>(null)
const actionDiagnostic = ref<DiagnosticViewModel | null>(null)
const operations = reactive<Record<string, { statusUrl: string; label: string; clientId: string }>>({})
/** Shown once after a create or rotate succeeded; the server returns the secret on the first read only. */
const credential = ref<{ clientId: string; secret: string | null; file: string | null } | null>(null)
const pending = shallowRef<{ action: 'rotate' | 'disable'; consumer: Consumer } | null>(null)
/** A create in progress; its consumer ID arrives with the finished operation. */
const creating = ref<{ clientId: string; statusUrl: string } | null>(null)
let seen = new Set<string>()

const columns: DataTableColumn[] = [
  { key: 'clientId', title: '客户端 ID' },
  { key: 'enabled', title: '状态' },
  { key: 'billingProjectId', title: '计费项目' },
  { key: 'allowedProfiles', title: '允许的规格' },
  { key: 'maxActiveSandboxes', title: '最大会话数', align: 'end' },
  { key: 'actions', title: '操作' },
]

const projectOptions = computed(() => (projects.projects.kind === 'success' ? projects.projects.data : []))

function projectName(id: string) {
  return projectOptions.value.find((project) => project.id === id)?.name ?? shortId(id)
}

/** Catalog profiles plus any the form still allows that were deleted since, so they can be unticked. */
const profileChoices = computed(() => {
  const names = profileNames.value ?? []
  return [...names, ...form.value.allowedProfiles.filter((name) => !names.includes(name))]
})

function profileLabel(name: string): string {
  return profileNames.value && !profileNames.value.includes(name) ? `${name}（已删除）` : name
}

/** A consumer may point at a cluster that is no longer registered; keep it visible (not selectable) instead of blanking the select. */
const unregisteredCluster = computed(() => clusters.value !== null && Boolean(form.value.defaultClusterId) && !clusters.value.some((cluster) => cluster.id === form.value.defaultClusterId))

async function load() {
  seen = new Set<string>()
  clients.value = { kind: 'loading', message: '加载应用…' }
  try {
    const page = await readCursorPage((cursor) => listConsumers({ query: { limit: 50, ...(cursor ? { cursor } : {}) } }), undefined, seen)
    nextCursor.value = page.nextCursor
    clients.value = page.items.length > 0 ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    clients.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'CLIENTS_LIST_FAILED', '加载应用失败。') }
  }
}

async function loadMore() {
  const cursor = nextCursor.value
  const loaded = clients.value
  if (!cursor || loaded.kind !== 'success') return
  try {
    const page = await readCursorPage((next) => listConsumers({ query: { limit: 50, ...(next ? { cursor: next } : {}) } }), cursor, seen)
    nextCursor.value = page.nextCursor
    clients.value = { kind: 'success', data: [...loaded.data, ...page.items] }
  } catch (error) {
    actionDiagnostic.value = diagnosticFromError(error, 'CLIENTS_LIST_MORE_FAILED', '加载更多应用失败。')
  }
}

async function loadProfiles(): Promise<unknown> {
  try {
    const page = await collectCursorPages((cursor) => listSandboxProfiles({ query: { limit: 200, ...(cursor ? { cursor } : {}) } }))
    profileNames.value = page.items.map((profile) => profile.name)
    return null
  } catch (error) {
    return error
  }
}

async function loadClusters(): Promise<unknown> {
  try {
    const page = await collectCursorPages((cursor) => listClusters({ query: { limit: 50, ...(cursor ? { cursor } : {}) } }))
    clusters.value = page.items
    return null
  } catch (error) {
    return error
  }
}

/** The profile and cluster catalogs the form chooses from. */
async function loadOptions() {
  const [profileError, clusterError] = await Promise.all([loadProfiles(), loadClusters()])
  optionsDiagnostic.value = clusterError
    ? diagnosticFromError(clusterError, 'CLUSTERS_LIST_FAILED', '加载集群失败，暂时无法选择默认集群，也无法判断现有默认集群是否仍已登记。')
    : profileError
      ? diagnosticFromError(profileError, 'SANDBOX_PROFILES_LIST_FAILED', '加载规格失败，无法选择允许的规格。')
      : null
}

function startCreate() {
  editing.value = null
  form.value = emptyForm()
  formError.value = ''
  submitDiagnostic.value = null
}

function startEdit(consumer: Consumer) {
  editing.value = consumer
  formError.value = ''
  submitDiagnostic.value = null
  form.value = {
    clientId: consumer.clientId,
    billingProjectId: consumer.billingProjectId,
    defaultClusterId: consumer.defaultClusterId,
    maxActiveSandboxes: String(consumer.maxActiveSandboxes ?? 20),
    allowedTenants: consumer.allowedTenants.join('\n'),
    allowedProfiles: [...consumer.allowedProfiles],
    canDelegateSubject: consumer.canDelegateSubject,
    enabled: consumer.enabled,
  }
}

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i

function settingsFromForm(): ConsumerSettings | null {
  const value = form.value
  const tenants = value.allowedTenants.split('\n').map((line) => line.trim()).filter(Boolean)
  const max = Number(value.maxActiveSandboxes)
  if (!editing.value && !/^[A-Za-z0-9._-]{1,128}$/.test(value.clientId)) formError.value = '客户端 ID 只能包含字母、数字、点、下划线和连字符，最长 128 个字符。'
  else if (!value.billingProjectId) formError.value = '请选择计费项目。'
  else if (!UUID.test(value.defaultClusterId)) formError.value = '请选择默认集群。'
  else if (!Number.isInteger(max) || max <= 0) formError.value = '最多同时运行的会话数必须是正整数。'
  else if (tenants.length === 0) formError.value = '至少填写一个允许的租户。'
  else if (value.allowedProfiles.length === 0) formError.value = '至少选择一个允许的规格。'
  else formError.value = ''
  if (formError.value) return null
  return {
    billingProjectId: value.billingProjectId,
    defaultClusterId: value.defaultClusterId,
    maxActiveSandboxes: max,
    allowedTenants: tenants,
    allowedProfiles: value.allowedProfiles,
    canDelegateSubject: value.canDelegateSubject,
    enabled: value.enabled,
  }
}

function track(consumerId: string, clientId: string, statusUrl: string, label: string) {
  operations[consumerId] = { statusUrl, label, clientId }
}

async function submit() {
  submitDiagnostic.value = null
  const settings = settingsFromForm()
  if (!settings) return
  submitting.value = true
  try {
    const current = editing.value
    const result = current
      ? await updateConsumer({ path: { id: current.consumerId }, headers: { 'Idempotency-Key': idempotencyKey(), 'If-Match': ifMatch(current.revision) }, body: settings })
      : await createConsumer({ headers: { 'Idempotency-Key': idempotencyKey() }, body: { ...settings, clientId: form.value.clientId } })
    if (result.error) {
      submitDiagnostic.value = adminFailure(result.error, 'CLIENT_SAVE_FAILED', '保存应用接入失败；表单内容已保留。').diagnostic
      return
    }
    if (current) track(current.consumerId, current.clientId, result.data.statusUrl, '修改')
    else creating.value = { clientId: form.value.clientId, statusUrl: result.data.statusUrl }
    startCreate()
  } finally {
    submitting.value = false
  }
}

async function runPending() {
  const action = pending.value
  pending.value = null
  if (!action) return
  actionDiagnostic.value = null
  const send = action.action === 'rotate' ? rotateConsumer : disableConsumer
  const result = await send({ path: { id: action.consumer.consumerId }, headers: { 'Idempotency-Key': idempotencyKey() } })
  if (result.error) {
    actionDiagnostic.value = diagnosticFromError(result.error, 'CLIENT_ACTION_FAILED', action.action === 'rotate' ? '轮换密钥失败。' : '停用失败。')
    return
  }
  track(action.consumer.consumerId, action.consumer.clientId, result.data.statusUrl, action.action === 'rotate' ? '轮换' : '停用')
}

/** Keep what a finished create/rotate returned; the secret is not readable again. */
function showCredential(clientId: string, snapshot: StatusSnapshot) {
  if (!snapshot.succeeded) return
  const { clientSecret, credentialFile } = consumerCredentialOf(snapshot.result)
  if (clientSecret || credentialFile) credential.value = { clientId, secret: clientSecret, file: credentialFile }
}

function onCreateDone(snapshot: StatusSnapshot) {
  const created = creating.value
  creating.value = null
  if (created) showCredential(created.clientId, snapshot)
  if (!snapshot.succeeded) actionDiagnostic.value = diagnosticFromError(snapshot.result, 'CLIENT_OPERATION_FAILED', '创建未完成。', false)
  void load()
}

async function onOperationDone(consumer: Consumer, snapshot: StatusSnapshot) {
  const operation = operations[consumer.consumerId]
  delete operations[consumer.consumerId]
  if (operation?.label === '轮换') showCredential(consumer.clientId, snapshot)
  if (!snapshot.succeeded) {
    actionDiagnostic.value = diagnosticFromError(snapshot.result, 'CLIENT_OPERATION_FAILED', `${operation?.label ?? '操作'}未完成。`, false)
  }
  const refreshed = await getConsumer({ path: { id: consumer.consumerId } })
  if (!refreshed.error && clients.value.kind === 'success') {
    clients.value = { kind: 'success', data: clients.value.data.map((item) => (item.consumerId === consumer.consumerId ? refreshed.data : item)) }
  }
}

void load()
void loadOptions()
</script>

<style scoped>
.client-admin-view {
  display: grid;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}

.page-header h1 {
  font: var(--md-sys-headline-small);
}

.page-header p,
.hint {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}

.form-card,
.credential-card {
  display: grid;
  gap: var(--space-3);
  padding: var(--space-5);
}

.form-card h2,
.credential-card h2,
.list-header h2 {
  font: var(--md-sys-title-medium);
}

.credential-card {
  border-color: var(--md-sys-color-tertiary);
}

.credential-value {
  padding: var(--space-1) var(--space-2);
  border-radius: var(--md-sys-shape-small);
  background: var(--md-sys-color-surface-container-low);
  word-break: break-all;
}

.secret-line {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}

.client-form {
  display: grid;
  gap: var(--space-3);
  max-width: 880px;
}

.grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(240px, 1fr));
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

.checks,
.checkbox,
.actions,
.row-actions,
.list-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}

.list-header {
  justify-content: space-between;
  margin-bottom: var(--space-3);
}

.mono {
  font-family: var(--md-sys-font-family-mono);
}

.form-error {
  color: var(--md-sys-color-error);
}

.load-more {
  display: flex;
  justify-content: center;
  margin-top: var(--space-3);
}
</style>
