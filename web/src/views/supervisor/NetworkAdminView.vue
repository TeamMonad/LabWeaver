<template>
  <div class="network-admin-view">
    <header class="page-header">
      <h1>网络</h1>
      <p>出网策略决定使用它的容器能访问哪些外部地址。所有策略都允许 DNS 和平台端点。修改策略后，平台会逐个重编译引用它的资源的网络策略，运行中的资源无需重启。</p>
    </header>

    <section class="md-card form-card" aria-labelledby="policy-form-title">
      <h2 id="policy-form-title">{{ editing ? `修改出网策略 ${editing.name}` : '新建出网策略' }}</h2>
      <form class="policy-form" novalidate @submit.prevent="review">
        <div class="grid">
          <label class="field">
            <span class="field-label">名称</span>
            <input v-model.trim="form.name" class="text-input mono" :disabled="Boolean(editing)" data-testid="policy-name" />
            <span v-if="errors.name" class="field-error">{{ errors.name }}</span>
          </label>
          <label class="field">
            <span class="field-label">说明</span>
            <input v-model="form.description" class="text-input" data-testid="policy-description" />
          </label>
        </div>
        <fieldset class="field">
          <legend class="field-label">模式</legend>
          <div class="checks">
            <label v-for="mode in MODES" :key="mode" class="checkbox">
              <input v-model="form.mode" type="radio" :value="mode" name="policy-mode" :data-testid="`policy-mode-${mode}`" />
              <span>{{ MODE_LABEL[mode] }}</span>
            </label>
          </div>
        </fieldset>

        <label v-if="form.mode === 'public'" class="field">
          <span class="field-label">TCP 端口（逗号或空格分隔）</span>
          <input v-model="form.tcpPorts" class="text-input mono" data-testid="policy-ports" />
          <span class="field-hint">放行到所有公网地址的这些端口；集群、节点和内网地址始终排除。</span>
          <span v-if="errors.tcpPorts" class="field-error">{{ errors.tcpPorts }}</span>
        </label>

        <div v-if="form.mode === 'allowlist'" class="field">
          <span class="field-label">规则（最多 64 条）</span>
          <div v-for="(row, index) in form.rules" :key="row.key" class="rule-row" :data-testid="`rule-${index}`">
            <AppSelect v-model="row.kind" :aria-label="`第 ${index + 1} 条规则类型`">
              <option value="fqdn">域名</option>
              <option value="cidr">网段</option>
            </AppSelect>
            <label class="field rule-value">
              <input
                v-model.trim="row.value"
                class="text-input mono"
                :placeholder="row.kind === 'fqdn' ? 'pypi.org 或 *.github.com' : '151.101.0.0/16'"
                :aria-label="`第 ${index + 1} 条规则${row.kind === 'fqdn' ? '域名' : '网段'}`"
                :aria-invalid="Boolean(errors.rows[row.key]?.value)"
                :data-testid="`rule-${index}-value`"
              />
              <span v-if="errors.rows[row.key]?.value" class="field-error" :data-testid="`rule-${index}-value-error`">{{ errors.rows[row.key]?.value }}</span>
            </label>
            <label class="field rule-ports">
              <input
                v-model="row.ports"
                class="text-input mono"
                placeholder="443"
                :aria-label="`第 ${index + 1} 条规则端口`"
                :aria-invalid="Boolean(errors.rows[row.key]?.ports)"
                :data-testid="`rule-${index}-ports`"
              />
              <span v-if="errors.rows[row.key]?.ports" class="field-error" :data-testid="`rule-${index}-ports-error`">{{ errors.rows[row.key]?.ports }}</span>
            </label>
            <button type="button" class="text-button small error" :disabled="form.rules.length === 1" @click="removeRule(row.key)">删除</button>
          </div>
          <button type="button" class="outlined-button small add-rule" :disabled="form.rules.length >= 64" @click="form.rules.push(ruleRow())">添加规则</button>
          <span class="field-hint">域名规则通过 DNS 解析结果放行；网段只能是公网 IPv4，不能与集群、节点或内网网段重叠。</span>
          <span v-if="errors.rules" class="field-error">{{ errors.rules }}</span>
        </div>

        <p v-if="form.mode === 'none'" class="hint">除 DNS 和平台端点外不允许任何出网。</p>

        <div class="actions">
          <button type="submit" class="filled-button" :disabled="saving" data-testid="policy-submit">{{ editing ? '检查并保存' : '创建策略' }}</button>
          <button v-if="editing" type="button" class="text-button" :disabled="saving" @click="startCreate">取消</button>
        </div>
        <DiagnosticBanner v-if="submitFailure" :diagnostic="submitFailure" />
      </form>
    </section>

    <section class="list-section" aria-labelledby="policies-title">
      <div class="list-header">
        <h2 id="policies-title">出网策略</h2>
        <button type="button" class="text-button small" @click="load">刷新</button>
      </div>
      <AsyncStateView :state="policies" empty-text="还没有出网策略。" @retry="load">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="data" aria-label="出网策略">
            <template #name="{ row }">
              <code>{{ row.name }}</code>
              <div v-if="row.description" class="hint">{{ row.description }}</div>
            </template>
            <template #mode="{ row }">{{ MODE_LABEL[row.mode as EgressMode] }}</template>
            <template #summary="{ row }"><span class="mono summary">{{ policySummary(row) }}</span></template>
            <template #affectedResources="{ row }">{{ row.affectedResources }}</template>
            <template #actions="{ row }">
              <span class="row-actions">
                <button type="button" class="text-button small" @click="startEdit(row)">修改</button>
                <button type="button" class="text-button small error" @click="pendingDelete = row">删除</button>
              </span>
            </template>
          </DataTable>
        </template>
      </AsyncStateView>
      <div v-if="deleteFailure" class="failure" data-testid="policy-delete-failure">
        <DiagnosticBanner :diagnostic="deleteFailure.diagnostic" />
        <ul v-if="deleteFailure.references.length" class="references">
          <li v-for="reference in deleteFailure.references" :key="`${reference.field}:${reference.message}`"><code>{{ referenceLabel(reference) }}</code></li>
        </ul>
      </div>
    </section>

    <ConfirmDialog
      :open="pendingSave !== null"
      :title="editing ? `保存出网策略 ${editing.name}？` : `创建出网策略 ${form.name}？`"
      :description="saveDescription"
      :confirm-text="editing ? '保存' : '创建'"
      severity="warning"
      @confirm="save"
      @cancel="pendingSave = null"
    />
    <ConfirmDialog
      :open="pendingDelete !== null"
      title="删除出网策略？"
      :description="`删除 ${pendingDelete?.name ?? ''}。仍有资源或规格使用它时删除会失败，并列出这些资源。`"
      confirm-text="删除"
      severity="error"
      @confirm="runDelete"
      @cancel="pendingDelete = null"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, ref, shallowRef } from 'vue'
import { createEgressPolicy, deleteEgressPolicy, listEgressPolicies, updateEgressPolicy } from '@labweaver/client-sdk'
import type { EgressMode, EgressPolicy } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { diagnosticFromError, extractProblemDetails, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure, referenceLabel, type AdminFailure } from '@/utils/adminDiagnostics'
import {
  MODE_LABEL,
  emptyPolicyForm,
  excludedRowKey,
  policyPatch,
  policySummary,
  policyToForm,
  ruleRow,
  validatePolicyForm,
  type PolicyBody,
  type PolicyErrors,
  type PolicyForm,
} from '@/utils/egress'
import { ifMatch } from '@/utils/format'

const MODES: EgressMode[] = ['public', 'allowlist', 'none']

const policies = ref<AsyncState<EgressPolicy[]>>({ kind: 'idle' })
const form = ref<PolicyForm>(emptyPolicyForm())
const editing = shallowRef<EgressPolicy | null>(null)
const errors = ref<PolicyErrors>({ rows: {} })
const saving = ref(false)
const submitFailure = ref<DiagnosticViewModel | null>(null)
const pendingSave = shallowRef<PolicyBody | null>(null)
const pendingDelete = shallowRef<EgressPolicy | null>(null)
const deleteFailure = shallowRef<AdminFailure | null>(null)

const columns: DataTableColumn[] = [
  { key: 'name', title: '名称' },
  { key: 'mode', title: '模式' },
  { key: 'summary', title: '放行内容' },
  { key: 'affectedResources', title: '使用中的资源', align: 'end' },
  { key: 'actions', title: '操作' },
]

const saveDescription = computed(() => {
  const policy = editing.value
  if (!policy) return '新策略创建后即可在运行规格中选择。'
  return policy.affectedResources > 0
    ? `当前有 ${policy.affectedResources} 个资源使用该策略。保存后平台会逐个重编译它们的网络策略（通常在 60 秒内生效，无需重启）；收紧规则会立即切断这些资源的相应连接。`
    : '当前没有资源使用该策略，保存后对新资源生效。'
})

async function load() {
  policies.value = { kind: 'loading', message: '加载出网策略…' }
  const result = await listEgressPolicies()
  if (result.error) {
    policies.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'EGRESS_POLICIES_LIST_FAILED', '加载出网策略失败。') }
    return
  }
  policies.value = result.data.items.length > 0 ? { kind: 'success', data: result.data.items } : { kind: 'empty' }
}

function startCreate() {
  editing.value = null
  form.value = emptyPolicyForm()
  errors.value = { rows: {} }
  submitFailure.value = null
}

function startEdit(policy: EgressPolicy) {
  editing.value = policy
  form.value = policyToForm(policy)
  errors.value = { rows: {} }
  submitFailure.value = null
}

function removeRule(key: number) {
  form.value.rules = form.value.rules.filter((row) => row.key !== key)
}

/** Validate, then show the impact (resources using the policy) before anything is sent. */
function review() {
  submitFailure.value = null
  const result = validatePolicyForm(form.value, !editing.value)
  if ('errors' in result) {
    errors.value = result.errors
    return
  }
  errors.value = { rows: {} }
  if (editing.value && Object.keys(policyPatch(editing.value, result.body)).length === 0) {
    submitFailure.value = makeDiagnostic('EGRESS_POLICY_UNCHANGED', '内容没有变化，无需保存。')
    return
  }
  pendingSave.value = result.body
}

/** Put a `cidr_excluded` answer on the rule row it names; other failures stay in the banner. */
function showSaveFailure(error: unknown) {
  const failure = adminFailure(error, 'EGRESS_POLICY_SAVE_FAILED', '保存出网策略失败；表单内容已保留。')
  if (failure.diagnostic.code === 'cidr_excluded') {
    const detail = extractProblemDetails(error)?.detail ?? ''
    const key = excludedRowKey(form.value, detail)
    if (key !== null) {
      errors.value = { rows: { [key]: { value: `该网段与平台保留网段（集群、节点或内网）重叠，不能放行。` } } }
      return
    }
  }
  submitFailure.value = failure.diagnostic
}

async function save() {
  const body = pendingSave.value
  pendingSave.value = null
  if (!body) return
  saving.value = true
  try {
    const current = editing.value
    const result = current
      ? await updateEgressPolicy({ path: { name: current.name }, headers: { 'If-Match': ifMatch(current.revision) }, body: policyPatch(current, body) })
      : await createEgressPolicy({ body: { ...body, name: form.value.name } })
    if (result.error) {
      showSaveFailure(result.error)
      return
    }
    startCreate()
    await load()
  } finally {
    saving.value = false
  }
}

async function runDelete() {
  const policy = pendingDelete.value
  pendingDelete.value = null
  if (!policy) return
  deleteFailure.value = null
  const result = await deleteEgressPolicy({ path: { name: policy.name } })
  if (result.error) {
    deleteFailure.value = adminFailure(result.error, 'EGRESS_POLICY_DELETE_FAILED', '删除出网策略失败。')
    return
  }
  if (editing.value?.name === policy.name) startCreate()
  await load()
}

void load()
</script>

<style scoped>
.network-admin-view {
  display: grid;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}

.page-header h1 {
  font: var(--md-sys-headline-small);
}

.page-header p,
.hint,
.field-hint {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}

.form-card {
  display: grid;
  gap: var(--space-3);
  padding: var(--space-5);
}

.form-card h2,
.list-header h2 {
  font: var(--md-sys-title-medium);
}

.policy-form {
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

.field-error {
  color: var(--md-sys-color-error);
  font: var(--md-sys-body-small);
}

.rule-row {
  display: grid;
  grid-template-columns: 120px minmax(200px, 2fr) minmax(120px, 1fr) auto;
  align-items: start;
  gap: var(--space-2);
}

.add-rule {
  justify-self: start;
}

.checks,
.checkbox,
.actions,
.row-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}

.list-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: var(--space-3);
}

.summary {
  font: var(--md-sys-body-small);
  word-break: break-all;
}

.failure,
.references {
  display: grid;
  gap: var(--space-1);
  margin-top: var(--space-2);
}

.references {
  padding-left: var(--space-4);
  font: var(--md-sys-body-small);
}

.mono {
  font-family: var(--md-sys-font-family-mono);
}
</style>
