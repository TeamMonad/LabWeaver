<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>组织</h1>
      <p>两级组织：学院，以及学院下的课题组或班级。组织管理员对本组织及下级组织的项目拥有查看、停止资源和打开终端/VNC/文件的权限，不能修改成员或删除项目。</p>
    </header>
    <div v-if="outcome && outcome.target === 'page'" class="org-outcome">
      <DiagnosticBanner :diagnostic="outcome.diagnostic" :severity="outcome.kind === 'success' ? 'info' : 'error'" data-testid="org-outcome" />
      <ul v-if="outcome.references.length" class="org-references" data-testid="org-references">
        <li v-for="reference in outcome.references" :key="`${reference.kind}:${reference.objectId}`" :data-testid="`org-reference-${reference.kind}`">
          <button v-if="reference.kind === 'organization' && organizationName(reference.objectId)" type="button" class="text-button small" @click="select(reference.objectId)">
            下级组织「{{ organizationName(reference.objectId) }}」
          </button>
          <span v-else>{{ projectReferenceLabel(reference) }}</span>
          <code class="lw-mono">{{ shortId(reference.objectId) }}</code>
          <CopyButton :text="reference.objectId" label="复制 ID" />
        </li>
      </ul>
    </div>

    <div class="org-layout">
      <section class="md-card lw-card" aria-labelledby="org-list-title">
        <h2 id="org-list-title">组织列表</h2>
        <form class="lw-form" @submit.prevent="create">
          <input v-model.trim="draft.name" class="text-input" maxlength="120" placeholder="组织名称" aria-label="组织名称" data-testid="org-new-name" />
          <div class="lw-form-row">
            <AppSelect v-model="draft.kind" aria-label="组织类型">
              <option value="college">学院</option>
              <option value="group">课题组 / 班级</option>
            </AppSelect>
            <AppSelect v-if="draft.kind === 'group'" v-model="draft.parentId" aria-label="所属学院">
              <option value="">选择所属学院</option>
              <option v-for="college in colleges" :key="college.id" :value="college.id">{{ college.name }}</option>
            </AppSelect>
          </div>
          <button type="submit" class="filled-button small" :disabled="!draft.name || (draft.kind === 'group' && !draft.parentId) || acting" data-testid="org-create">新建组织</button>
        </form>
        <AsyncStateView :state="organizations" empty-text="还没有组织。" @retry="load">
          <template #success>
            <ul class="org-tree">
              <li v-for="college in colleges" :key="college.id">
                <button type="button" class="org-item" :class="{ active: selectedId === college.id }" @click="select(college.id)">
                  <strong>{{ college.name }}</strong><span class="lw-hint">学院</span>
                </button>
                <ul v-if="groupsOf(college.id).length" class="org-tree org-tree--nested">
                  <li v-for="group in groupsOf(college.id)" :key="group.id">
                    <button type="button" class="org-item" :class="{ active: selectedId === group.id }" @click="select(group.id)">
                      <span>{{ group.name }}</span><span class="lw-hint">课题组 / 班级</span>
                    </button>
                  </li>
                </ul>
              </li>
            </ul>
          </template>
        </AsyncStateView>
      </section>

      <section v-if="selected" class="md-card lw-card" aria-labelledby="org-detail-title">
        <h2 id="org-detail-title">{{ selected.name }}</h2>
        <form class="lw-form-row" @submit.prevent="rename">
          <label class="lw-field lw-field--wide">
            <span class="lw-field-label">名称</span>
            <input v-model.trim="editName" class="text-input" maxlength="120" />
          </label>
          <button type="submit" class="tonal-button small" :disabled="!editName || editName === selected.name || acting">保存</button>
          <button type="button" class="outlined-button small danger-button" :disabled="acting" @click="confirmDelete = true">删除组织</button>
        </form>

        <div class="lw-tabs" role="tablist" aria-label="组织设置">
          <button v-for="(label, tab) in TABS" :key="tab" type="button" role="tab" class="lw-tab" :class="{ active: detailTab === tab }" :aria-selected="detailTab === tab" @click="detailTab = tab">{{ label }}</button>
        </div>

        <OrganizationSubjectsPanel v-if="detailTab === 'members' || detailTab === 'admins'" :key="`${selected.id}:${detailTab}`" :organization-id="selected.id" :kind="detailTab" />

        <div v-else-if="detailTab === 'import'" class="lw-form">
          <CsvTextInput
            v-model="csvText"
            label="成员 CSV"
            :hint="`每行：username 或 username,organization；第二列为「${selected.name}」或其下级组织的名称，留空时加入「${selected.name}」。`"
            placeholder="2024001,网络课题组"
            testid="org-csv"
          />
          <div class="lw-actions">
            <button type="button" class="filled-button" :disabled="!csvText.trim() || acting" data-testid="org-csv-submit" @click="importMembers">导入</button>
          </div>
          <OperationTracker v-if="importResult?.statusUrl" :status-url="importResult.statusUrl" label="后台处理" @done="onImportDone" />
          <CsvResultsTable v-if="importResult" :rows="importResult.rows" title="逐行结果" :pending="Boolean(importResult.statusUrl)" />
        </div>

        <div v-else class="lw-form">
          <p class="lw-hint">统一认证用户首次登录时，department 属性等于规则值的用户自动加入本组织。规则只在首次登录建档时执行。</p>
          <form class="lw-form-row" @submit.prevent="addRule">
            <label class="lw-field lw-field--wide">
              <span class="lw-field-label">department 等于</span>
              <input
                v-model.trim="ruleValue"
                class="text-input"
                maxlength="200"
                :aria-invalid="outcome?.target === 'rule'"
                data-testid="org-rule-value"
              />
            </label>
            <button type="submit" class="tonal-button small" :disabled="!ruleValue || acting">添加规则</button>
          </form>
          <DiagnosticBanner v-if="outcome?.target === 'rule'" :diagnostic="outcome.diagnostic" data-testid="org-rule-failure" />
          <AsyncStateView :state="rules" empty-text="还没有自动加入规则。" @retry="loadRules">
            <template #success="{ data }">
              <ul class="org-rules">
                <li v-for="rule in data" :key="rule.id">
                  <code class="lw-mono">department = {{ rule.value }}</code>
                  <button type="button" class="text-button small error" :disabled="acting" @click="removeRule(rule)">删除</button>
                </li>
              </ul>
            </template>
          </AsyncStateView>
        </div>
      </section>
    </div>

    <ConfirmDialog
      :open="confirmDelete"
      title="删除组织？"
      description="组织仍有下级组织或项目时不会删除。删除后其成员、管理员和自动加入规则一并移除，不可撤销。"
      confirm-text="删除"
      severity="error"
      @confirm="remove"
      @cancel="confirmDelete = false"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, reactive, ref, watch, onMounted } from 'vue'
import {
  createAssignmentRule,
  createOrganization,
  deleteAssignmentRule,
  deleteOrganization,
  importOrganizationMembers,
  listAssignmentRules,
  listOrganizations,
  updateOrganization,
} from '@labweaver/client-sdk'
import type { AssignmentRule, Organization, OrganizationKind } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import CopyButton from '@/components/common/CopyButton.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import OperationTracker from '@/components/common/OperationTracker.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import CsvResultsTable from '@/components/supervisor/CsvResultsTable.vue'
import CsvTextInput from '@/components/supervisor/CsvTextInput.vue'
import OrganizationSubjectsPanel from '@/components/supervisor/OrganizationSubjectsPanel.vue'
import { diagnosticFromError, extractProblemDetails, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { accountResultRows, mergeAccountRows, type AccountResultRow } from '@/utils/accounts'
import { adminFailure } from '@/utils/adminDiagnostics'
import { collectCursorPages } from '@/utils/cursorPagination'
import { idempotencyKey, ifMatch, shortId } from '@/utils/format'
import { projectReferenceLabel, projectReferencesOf, type ProjectReference } from '@/utils/projectReferences'
import type { StatusSnapshot } from '@/utils/statusUrl'

const TABS = { members: '成员', admins: '管理员', import: 'CSV 导入', rules: '自动加入规则' } as const
type Tab = keyof typeof TABS

const organizations = ref<AsyncState<Organization[]>>({ kind: 'idle' })
const selectedId = ref<string | null>(null)
const detailTab = ref<Tab>('members')
const draft = reactive<{ name: string; kind: OrganizationKind; parentId: string }>({ name: '', kind: 'college', parentId: '' })
const editName = ref('')
const acting = ref(false)
/**
 * Result of the last action. A `rule` failure is shown under the rule input;
 * `references` are the groups and projects that keep an organization from being deleted.
 */
interface Outcome {
  kind: 'success' | 'error'
  diagnostic: DiagnosticViewModel
  target: 'page' | 'rule'
  references: ProjectReference[]
}
const outcome = ref<Outcome | null>(null)
const confirmDelete = ref(false)
const csvText = ref('')
const importResult = ref<{ rows: AccountResultRow[]; statusUrl: string | null } | null>(null)
const rules = ref<AsyncState<AssignmentRule[]>>({ kind: 'idle' })
const ruleValue = ref('')

const all = computed(() => (organizations.value.kind === 'success' ? organizations.value.data : []))
const colleges = computed(() => all.value.filter((organization) => !organization.parentId))
const selected = computed(() => all.value.find((organization) => organization.id === selectedId.value) ?? null)

function groupsOf(parentId: string) {
  return all.value.filter((organization) => organization.parentId === parentId)
}

function fail(error: unknown, code: string, message: string, target: Outcome['target'] = 'page') {
  const failure = adminFailure(error, code, message)
  outcome.value = { kind: 'error', diagnostic: failure.diagnostic, target, references: projectReferencesOf(failure.references) }
}

function succeed(code: string, message: string) {
  outcome.value = { kind: 'success', diagnostic: makeDiagnostic(code, message), target: 'page', references: [] }
}

function organizationName(id: string): string | undefined {
  return all.value.find((organization) => organization.id === id)?.name
}

async function load() {
  organizations.value = { kind: 'loading', message: '加载组织…' }
  try {
    const page = await collectCursorPages((cursor) => listOrganizations({ query: { limit: 100, ...(cursor ? { cursor } : {}) } }))
    organizations.value = page.items.length ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    organizations.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'ORGS_LOAD_FAILED', '加载组织失败。') }
  }
}

function select(id: string) {
  if (selectedId.value !== id) {
    importResult.value = null
    csvText.value = ''
  }
  selectedId.value = id
}

async function run(work: () => Promise<void>) {
  acting.value = true
  outcome.value = null
  try {
    await work()
  } finally {
    acting.value = false
  }
}

const create = () => run(async () => {
  const result = await createOrganization({
    headers: { 'Idempotency-Key': idempotencyKey() },
    body: { name: draft.name, kind: draft.kind, parentId: draft.kind === 'group' ? draft.parentId : null },
  })
  if (result.error) return fail(result.error, 'ORG_CREATE_FAILED', '新建组织失败。')
  succeed('ORG_CREATED', `组织 ${result.data.name} 已创建。`)
  draft.name = ''
  await load()
  selectedId.value = result.data.id
})

const rename = () => run(async () => {
  const organization = selected.value
  if (!organization) return
  const result = await updateOrganization({
    path: { id: organization.id },
    headers: { 'Idempotency-Key': idempotencyKey(), 'If-Match': ifMatch(organization.revision) },
    body: { name: editName.value },
  })
  if (result.error) return fail(result.error, 'ORG_UPDATE_FAILED', '保存组织失败。')
  succeed('ORG_UPDATED', '组织名称已保存。')
  await load()
})

const remove = () => run(async () => {
  confirmDelete.value = false
  const organization = selected.value
  if (!organization) return
  const result = await deleteOrganization({
    path: { id: organization.id },
    headers: { 'Idempotency-Key': idempotencyKey(), 'If-Match': ifMatch(organization.revision) },
  })
  if (result.error) return fail(result.error, 'ORG_DELETE_FAILED', '删除组织失败。')
  succeed('ORG_DELETED', `组织 ${organization.name} 已删除。`)
  selectedId.value = null
  await load()
})

const importMembers = () => run(async () => {
  const organization = selected.value
  if (!organization) return
  importResult.value = null
  const result = await importOrganizationMembers({ path: { id: organization.id }, headers: { 'Idempotency-Key': idempotencyKey() }, body: { csv: csvText.value } })
  if (result.error) return fail(result.error, 'ORG_IMPORT_FAILED', '导入成员失败。')
  const background = result.data.rows.some((row) => row.status === 'accepted') && result.data.statusUrl ? result.data.statusUrl : null
  importResult.value = { rows: result.data.rows, statusUrl: background }
  csvText.value = ''
})

function onImportDone(snapshot: StatusSnapshot) {
  const current = importResult.value
  if (!current) return
  importResult.value = { rows: mergeAccountRows(current.rows, accountResultRows(snapshot.result)), statusUrl: null }
  if (!snapshot.succeeded) fail(snapshot.result, 'ORG_IMPORT_INCOMPLETE', '后台导入没有完成。')
}

async function loadRules() {
  const organization = selected.value
  if (!organization) return
  rules.value = { kind: 'loading' }
  const result = await listAssignmentRules({ path: { id: organization.id } })
  if (result.error) {
    rules.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'ORG_RULES_LOAD_FAILED', '加载规则失败。') }
    return
  }
  rules.value = result.data.length ? { kind: 'success', data: result.data } : { kind: 'empty' }
}

const addRule = () => run(async () => {
  const organization = selected.value
  if (!organization) return
  const result = await createAssignmentRule({ path: { id: organization.id }, headers: { 'Idempotency-Key': idempotencyKey() }, body: { attribute: 'department', value: ruleValue.value } })
  if (result.error) {
    fail(result.error, 'ORG_RULE_CREATE_FAILED', '添加规则失败。', 'rule')
    // The server names the organization that already owns the value.
    const owner = extractProblemDetails(result.error)?.violations?.find((violation) => violation.field === 'value')?.message
    const ownerName = owner && organizationName(owner)
    if (outcome.value?.diagnostic.code === 'org_rule_duplicate' && ownerName) {
      outcome.value.diagnostic.message = `这个 department 值已经是「${ownerName}」的自动加入规则。`
    }
    return
  }
  ruleValue.value = ''
  await loadRules()
})

const removeRule = (rule: AssignmentRule) => run(async () => {
  const result = await deleteAssignmentRule({ path: { id: rule.organizationId, ruleId: rule.id }, headers: { 'Idempotency-Key': idempotencyKey() } })
  if (result.error) return fail(result.error, 'ORG_RULE_DELETE_FAILED', '删除规则失败。')
  await loadRules()
})

watch(selected, (organization) => {
  editName.value = organization?.name ?? ''
}, { immediate: true })

watch([selectedId, detailTab], ([id, tab]) => {
  if (id && tab === 'rules') void loadRules()
})

onMounted(load)
</script>

<style scoped>
.org-layout {
  display: grid;
  grid-template-columns: minmax(260px, 340px) minmax(0, 1fr);
  gap: var(--space-4);
  align-items: start;
}

@media (max-width: 900px) {
  .org-layout {
    grid-template-columns: 1fr;
  }
}

.org-tree {
  display: grid;
  gap: var(--space-1);
  list-style: none;
}

.org-tree--nested {
  margin-top: var(--space-1);
  padding-left: var(--space-4);
}

.org-item {
  display: flex;
  width: 100%;
  align-items: baseline;
  justify-content: space-between;
  gap: var(--space-2);
  padding: var(--space-2) var(--space-3);
  border: 1px solid transparent;
  border-radius: var(--md-sys-shape-small);
  background: transparent;
  text-align: start;
  cursor: pointer;
}

.org-item.active,
.org-item:hover {
  border-color: var(--md-sys-color-outline-variant);
  background: var(--md-sys-color-surface-container-low);
}

.org-rules {
  display: grid;
  gap: var(--space-1);
  list-style: none;
}

.org-rules li {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-3);
}

.org-outcome {
  display: grid;
  gap: var(--space-2);
}

.org-references {
  display: grid;
  gap: var(--space-1);
  padding-left: var(--space-5);
  font: var(--md-sys-body-small);
}

.org-references li {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}
</style>
