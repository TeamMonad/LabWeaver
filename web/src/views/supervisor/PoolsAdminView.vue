<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>资源池</h1>
      <p>平台根池、组织池和课程池按“已分配不超过上限”记账：子池上限与池内项目上限之和不能超过本池上限。把上限调到已分配量以下是允许的——该池会被标记为超配，只拒绝新的分配，已经分配的不收回。</p>
    </header>

    <DiagnosticBanner v-if="outcome" :diagnostic="outcome.diagnostic" :severity="outcome.kind === 'success' ? 'info' : 'error'" :retryable="false" />
    <ConfirmDialog
      :open="!!pending"
      :title="pending?.body.creditsAccountProjectId === null ? '解除 Credits 账户绑定？' : '更改 Credits 账户绑定？'"
      :description="pending?.description ?? ''"
      :confirm-text="pending?.body.creditsAccountProjectId === null ? '确认解绑并保存' : '确认绑定并保存'"
      severity="warning"
      @cancel="pending = null"
      @confirm="confirmBinding"
    />

    <section class="md-card lw-card" aria-labelledby="pool-list-title">
      <div class="pool-list-header">
        <h2 id="pool-list-title">资源池</h2>
        <button type="button" class="text-button small" :disabled="loading || saving" @click="load">刷新</button>
      </div>
      <AsyncStateView :state="pools" empty-text="还没有资源池。" @retry="load">
        <template #success="{ data }">
          <DataTable :columns="poolColumns" :rows="data" interactive aria-label="资源池" @row-click="select">
            <template #kind="{ row }"><span class="lw-badge">{{ KIND_LABEL[row.kind as PoolKind] }}</span></template>
            <template #owner="{ row }">
              <button type="button" class="text-button small" :disabled="saving" @click.stop="select(row)">{{ ownerLabel(row) }}</button>
            </template>
            <template #cpu="{ row }">{{ row.cpu }}</template>
            <template #memory="{ row }">{{ row.memory }}</template>
            <template #storageGib="{ row }">{{ row.storageGib }}</template>
            <template #gpu="{ row }">{{ row.gpu }}</template>
            <template #vmCount="{ row }">{{ row.vmCount }}</template>
            <template #overcommitted="{ row }">
              <GcpStatusPill :state="row.overcommitted ? 'failed' : 'ready'" :label="row.overcommitted ? '超配' : '正常'" size="sm" />
            </template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>

    <section v-if="selected" class="md-card lw-card" aria-labelledby="pool-detail-title">
      <h2 id="pool-detail-title">{{ KIND_LABEL[selected.kind] }} · {{ ownerLabel(selected) }}</h2>
      <p class="lw-hint">
        池 ID <code class="lw-mono">{{ selected.id }}</code> · 版本 {{ selected.revision }} · 更新于 {{ formatTimestamp(selected.updatedAt) }}
      </p>
      <div v-if="selected.parentPoolId" class="lw-actions">
        <button v-if="parentPool" type="button" class="text-button small" :disabled="saving" data-testid="pool-parent" @click="select(parentPool)">
          查看上级池：{{ KIND_LABEL[parentPool.kind] }} · {{ ownerLabel(parentPool) }}
        </button>
        <p v-else class="lw-hint">上级池不在当前可见列表中，请核对权限与池绑定。</p>
      </div>
      <p v-if="selected.kind === 'course'" class="lw-hint">课程池总上限与单学生上限分别管理。新增执行项目须能容纳整份额度，组织池和平台根池也不能超配。请在课程「并发与预留」核对最新余量和单学生审批状态。</p>
      <section aria-labelledby="pool-allocation-title">
        <h3 id="pool-allocation-title">已分配与上限</h3>
        <AsyncStateView :state="allocation" empty-text="这个池还没有分配记录。" @retry="loadAllocation">
          <template #success="{ data }">
            <div class="pool-allocations">
              <UsageBar
                v-for="row in allocationRows(data)"
                :key="row.label"
                :label="row.label"
                :usage="row.usage"
                :format="row.format"
              />
            </div>
            <p class="lw-hint">
              {{ selected.kind === 'course' ? '已分配量包含尚未释放的学生和小组执行项目预留。' : '已分配量 = 子池上限 + 池内项目上限。' }}
              <template v-if="data.concurrencyCap != null">课程并发上限 {{ data.concurrencyCap }}，等待启动 {{ data.waiting ?? 0 }} 个。</template>
              <template v-if="data.running">正在运行：CPU {{ data.running.cpu ?? '0' }}、内存 {{ data.running.memory ?? '0' }}、VM {{ data.running.vmCount ?? 0 }}。</template>
            </p>
          </template>
        </AsyncStateView>
      </section>
      <form class="lw-form" aria-labelledby="pool-detail-title" :inert="saving" novalidate @submit.prevent="save">
        <div class="lw-form-row">
          <label class="lw-field">
            <span class="lw-field-label">CPU 上限（核，或带 m 的毫核）</span>
            <input v-model.trim="form.cpu" class="text-input lw-mono" data-testid="pool-cpu" />
            <span v-if="errors.cpu" class="lw-form-error">{{ errors.cpu }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">内存上限（如 64Gi）</span>
            <input v-model.trim="form.memory" class="text-input lw-mono" data-testid="pool-memory" />
            <span v-if="errors.memory" class="lw-form-error">{{ errors.memory }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">存储上限（GiB）</span>
            <input v-model.trim="form.storageGib" class="text-input" inputmode="numeric" data-testid="pool-storage" />
            <span v-if="errors.storageGib" class="lw-form-error">{{ errors.storageGib }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">GPU 上限（块）</span>
            <input v-model.trim="form.gpu" class="text-input" inputmode="numeric" data-testid="pool-gpu" />
            <span v-if="errors.gpu" class="lw-form-error">{{ errors.gpu }}</span>
          </label>
          <label class="lw-field">
            <span class="lw-field-label">VM 数量上限</span>
            <input v-model.trim="form.vmCount" class="text-input" inputmode="numeric" data-testid="pool-vm-count" />
            <span v-if="errors.vmCount" class="lw-form-error">{{ errors.vmCount }}</span>
          </label>
        </div>
        <template v-if="canBind(selected)">
          <label class="lw-field" for="pool-credits-project">
            <span class="lw-field-label">Credits 账户项目</span>
            <span id="pool-binding-hint" class="lw-hint">当前：{{ accountLabel(selected.creditsAccountProjectId) }}。{{ selected.kind === 'platform' ? '仅可绑定不属于组织的项目。' : '仅可绑定本组织项目。' }}选择“未绑定”并确认保存才会解绑。</span>
            <AppSelect
              id="pool-credits-project"
              :model-value="bindingChange === undefined ? selected.creditsAccountProjectId ?? '' : bindingChange ?? ''"
              :disabled="loadingProjects || !!projectError || saving"
              aria-describedby="pool-binding-hint"
              data-testid="pool-credits-project"
              @update:model-value="chooseBinding"
            >
              <option value="">未绑定</option>
              <option v-if="unlistedBinding" :value="unlistedBinding">{{ accountLabel(unlistedBinding) }}（当前绑定）</option>
              <option v-for="project in creditsCandidates" :key="project.id" :value="project.id">{{ project.name }} · {{ shortId(project.id) }}</option>
            </AppSelect>
          </label>
          <DiagnosticBanner v-if="projectError" :diagnostic="projectError" :retryable="true" @retry="loadProjects" />
          <p class="lw-hint">计费已开启或已预约开启时，改绑或解绑后仍须至少有一个池绑定余额为正的账户。具体用量按实际付款项目扣款。</p>
        </template>
        <p v-else class="lw-hint">课程池的付款账户由课程管理，修改上限不会更改绑定。</p>
        <p class="lw-hint">保存时带上当前版本号；其他管理员先一步修改过这个池时，保存会被拒绝，请刷新后重试。</p>
        <div class="lw-actions">
          <button type="submit" class="filled-button" :disabled="saving" data-testid="pool-save">{{ bindingChange === undefined ? '保存上限' : '核对并保存' }}</button>
          <button type="button" class="text-button" :disabled="saving" @click="fillForm(selected)">还原</button>
        </div>
      </form>
    </section>

    <section class="md-card lw-card" aria-labelledby="pool-usage-title">
      <h2 id="pool-usage-title">组织用量</h2>
      <p class="lw-hint">按浏览器本地日期查询，从开始日零点到结束日次日零点，最长 366 天。仅统计完全落在范围内的计量区间，Credits 花费以已入账金额为准。</p>
      <form class="lw-form-row" novalidate @submit.prevent="loadUsage">
        <label class="lw-field">
          <span class="lw-field-label">组织</span>
          <AppSelect v-model="usageForm.organizationId" aria-label="组织" data-testid="pool-usage-organization">
            <option value="">选择组织</option>
            <option v-for="organization in organizations" :key="organization.id" :value="organization.id">{{ organization.name }}</option>
          </AppSelect>
        </label>
        <label class="lw-field">
          <span class="lw-field-label">分组</span>
          <AppSelect v-model="usageForm.groupBy" aria-label="用量分组" data-testid="pool-usage-group">
            <option value="project">项目</option>
            <option value="course">课程</option>
            <option value="user">用户</option>
          </AppSelect>
        </label>
        <label class="lw-field">
          <span class="lw-field-label">开始日期</span>
          <input v-model="usageForm.fromDay" type="date" class="text-input" data-testid="pool-usage-from" />
        </label>
        <label class="lw-field">
          <span class="lw-field-label">结束日期（含当天）</span>
          <input v-model="usageForm.toDay" type="date" class="text-input" data-testid="pool-usage-to" />
        </label>
        <button type="submit" class="filled-button small" :disabled="usageLoading" data-testid="pool-usage-query">查询</button>
      </form>
      <p v-if="usageError" class="lw-form-error" role="alert">{{ usageError }}</p>
      <AsyncStateView :state="usage" empty-text="所选范围内没有用量。" @retry="loadUsage">
        <template #success="{ data }">
          <DataTable :columns="usageColumns" :rows="data" aria-label="组织用量">
            <template #groupId="{ row }"><code class="lw-mono">{{ row.groupId || '（无）' }}</code></template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>

    <section class="md-card lw-card" aria-labelledby="pool-credits-title">
      <h2 id="pool-credits-title">资源池 Credits 账户</h2>
      <p class="lw-hint">这里列出各池已绑定项目的余额。改绑或解绑不会转移余额或撤销历史流水。账户余额在“计费”页发放、转移和冲正。</p>
      <AsyncStateView :state="accounts" empty-text="没有绑定 Credits 账户的资源池。" @retry="loadAccounts">
        <template #success="{ data }">
          <DataTable :columns="accountColumns" :rows="data" aria-label="资源池 Credits 账户">
            <template #pool="{ row }">{{ row.poolLabel }}</template>
            <template #projectId="{ row }"><code class="lw-mono">{{ row.projectId }}</code></template>
            <template #balance="{ row }">{{ row.balance }}</template>
            <template #spent="{ row }">{{ row.spent }}</template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, reactive, ref, shallowRef, watch } from 'vue'
import { useRoute } from 'vue-router'
import { getOrganizationUsage, getPoolAllocation, getProjectCreditAccount, listOrganizations, listPlatformProjects, listPools, updatePool } from '@labweaver/client-sdk'
import type { CreditAccount, Organization, PlatformProject, Pool, PoolAllocation, PoolKind, RequestedResources, UpdatePool, UsageExportRow } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import UsageBar from '@/components/common/UsageBar.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { collectCursorPages } from '@/utils/cursorPagination'
import { formatBytes, formatTimestamp, idempotencyKey, ifMatch, shortId } from '@/utils/format'
import { parseQuantity, validCpuQuantity, validMemoryQuantity } from '@/utils/quantity'
import { localDate, usageWindow } from '@/utils/usage'

const KIND_LABEL: Record<PoolKind, string> = { platform: '平台根池', organization: '组织池', course: '课程池' }

interface PoolForm {
  cpu: string
  memory: string
  storageGib: string
  gpu: string
  vmCount: string
}
type PoolErrors = Partial<Record<keyof PoolForm, string>>
interface AccountRow {
  id: string
  poolLabel: string
  projectId: string
  balance: string
  spent: string
}

const pools = ref<AsyncState<Pool[]>>({ kind: 'idle' })
const allocation = ref<AsyncState<PoolAllocation>>({ kind: 'idle' })
const organizations = ref<Organization[]>([])
const accounts = ref<AsyncState<AccountRow[]>>({ kind: 'idle' })
const route = useRoute()
const selectedId = ref<string | null>(null)
const form = reactive<PoolForm>({ cpu: '', memory: '', storageGib: '', gpu: '', vmCount: '' })
// Only the picker can request a change. A missing catalog entry is not an unbind.
const bindingChange = ref<string | null>()
const pending = shallowRef<{ pool: Pool; body: UpdatePool; description: string } | null>(null)
const loadingProjects = ref(false)
const projectError = ref<DiagnosticViewModel | null>(null)
const projects = ref<PlatformProject[]>([])
const errors = ref<PoolErrors>({})
const loading = ref(false)
const saving = ref(false)
const outcome = ref<{ kind: 'success' | 'error'; diagnostic: DiagnosticViewModel } | null>(null)

const poolColumns: DataTableColumn[] = [
  { key: 'kind', title: '类型' },
  { key: 'owner', title: '所属' },
  { key: 'cpu', title: 'CPU 上限', align: 'end' },
  { key: 'memory', title: '内存上限', align: 'end' },
  { key: 'storageGib', title: '存储（GiB）', align: 'end' },
  { key: 'gpu', title: 'GPU', align: 'end' },
  { key: 'vmCount', title: 'VM', align: 'end' },
  { key: 'overcommitted', title: '状态' },
]
const usageColumns: DataTableColumn[] = [
  { key: 'groupId', title: '分组键' },
  { key: 'vcpuHours', title: 'CPU 小时', align: 'end' },
  { key: 'gibMemoryHours', title: '内存 GiB·小时', align: 'end' },
  { key: 'gibStorageHours', title: '存储 GiB·小时', align: 'end' },
  { key: 'gpuHours', title: 'GPU 小时', align: 'end' },
  { key: 'credits', title: 'Credits', align: 'end' },
]
const usage = ref<AsyncState<UsageExportRow[]>>({ kind: 'idle' })
const usageLoading = ref(false)
const usageError = ref('')
const today = new Date()
const usageForm = reactive({ organizationId: '', groupBy: 'project' as 'project' | 'course' | 'user', fromDay: localDate(today), toDay: localDate(today) })
const accountColumns: DataTableColumn[] = [
  { key: 'pool', title: '资源池' },
  { key: 'projectId', title: '账户项目' },
  { key: 'balance', title: '余额', align: 'end' },
  { key: 'spent', title: '已花费', align: 'end' },
]

const selected = computed<Pool | null>(() => (pools.value.kind === 'success'
  ? pools.value.data.find((pool) => pool.id === selectedId.value) ?? null
  : null))

const parentPool = computed(() => pools.value.kind === 'success'
  ? pools.value.data.find(pool => pool.id === selected.value?.parentPoolId) : undefined)

function selectFromRoute(rows: Pool[]) {
  const requested = route.query.poolId
  pending.value = null
  outcome.value = null
  if (requested !== undefined) {
    selectedId.value = rows.find(pool => pool.id === requested)?.id ?? null
    if (!selectedId.value) {
      outcome.value = { kind: 'error', diagnostic: makeDiagnostic('POOL_LINK_UNAVAILABLE', '链接中的资源池不存在或不可见。未选中其他池，请核对链接或从列表重新选择。') }
    }
  } else {
    selectedId.value = rows.find(pool => pool.id === selectedId.value)?.id ?? rows[0]?.id ?? null
  }
  if (selected.value) fillForm(selected.value)
}
watch(() => route.query.poolId, () => {
  if (pools.value.kind !== 'success') return
  selectFromRoute(pools.value.data)
  void loadAllocation()
})

const creditsCandidates = computed<PlatformProject[]>(() => {
  const pool = selected.value
  if (!pool) return []
  if (pool.kind === 'organization') return projects.value.filter((project) => project.organizationId === pool.ownerId)
  if (pool.kind === 'platform') return projects.value.filter((project) => !project.organizationId)
  return []
})

const unlistedBinding = computed(() => {
  const current = selected.value?.creditsAccountProjectId
  return current && !creditsCandidates.value.some((project) => project.id === current) ? current : null
})
function canBind(pool: Pool) {
  return pool.kind === 'organization' || pool.kind === 'platform'
}
function accountLabel(id?: string | null) {
  if (!id) return '未绑定'
  const project = projects.value.find((item) => item.id === id)
  return project ? `${project.name}（${id}）` : id
}
function chooseBinding(value: unknown) {
  const pool = selected.value
  if (!pool || !canBind(pool) || typeof value !== 'string' || loadingProjects.value || projectError.value) return
  if (value === (pool.creditsAccountProjectId ?? '')) bindingChange.value = undefined
  else if (value === '') bindingChange.value = null
  else if (creditsCandidates.value.some((item) => item.id === value)) bindingChange.value = value
}

function boundedCount(value: string, max: number): number | null {
  if (!/^\d+$/.test(value)) return null
  const parsed = Number(value)
  return parsed <= max ? parsed : null
}

function usageRow(label: string, allocated: string | null | undefined, ceiling: string | null | undefined, format: (value: number) => string) {
  const requested = parseQuantity(allocated ?? null)
  const allocatable = parseQuantity(ceiling ?? null)
  return {
    label,
    format,
    usage: {
      requested,
      allocatable,
      fraction: requested !== null && allocatable ? Math.min(requested / allocatable, 1) : null,
    },
  }
}

function allocationRows(data: PoolAllocation) {
  const allocated: RequestedResources = data.allocated
  return [
    usageRow('CPU', allocated.cpu, selected.value?.cpu, (value) => `${Number(value.toFixed(2))} 核`),
    usageRow('内存', allocated.memory, selected.value?.memory, formatBytes),
    usageRow('存储', String(allocated.storageGib ?? 0), String(selected.value?.storageGib ?? 0), (value) => `${value} GiB`),
    usageRow('GPU', allocated.gpu, selected.value?.gpu, (value) => `${value} 块`),
    usageRow('VM', String(allocated.vmCount ?? 0), String(selected.value?.vmCount ?? 0), (value) => `${value} 台`),
  ]
}

async function loadAllocation() {
  const pool = selected.value
  if (!pool) {
    allocation.value = { kind: 'idle' }
    return
  }
  const id = pool.id
  allocation.value = { kind: 'loading', message: '加载分配情况…' }
  try {
    const result = await getPoolAllocation({ path: { id } })
    if (result.error) throw result.error
    if (pool === selected.value) allocation.value = { kind: 'success', data: result.data }
  } catch (error) {
    if (pool === selected.value) allocation.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'POOL_ALLOCATION_LOAD_FAILED', '加载分配情况失败。') }
  }
}

function ownerLabel(pool: Pool): string {
  if (pool.kind === 'platform') return '全平台'
  if (!pool.ownerId) return '—'
  return organizations.value.find((organization) => organization.id === pool.ownerId)?.name ?? shortId(pool.ownerId)
}

function fillForm(pool: Pool) {
  form.cpu = pool.cpu
  form.memory = pool.memory
  form.storageGib = String(pool.storageGib)
  form.gpu = pool.gpu
  form.vmCount = String(pool.vmCount)
  bindingChange.value = undefined
  pending.value = null
  errors.value = {}
}

function select(row: unknown) {
  if (saving.value || pending.value) return
  const pool = row as Pool
  outcome.value = null
  selectedId.value = pool.id
  fillForm(pool)
  void loadAllocation()
}

function validate(pool: Pool): { body: UpdatePool } | { errors: PoolErrors } {
  const next: PoolErrors = {}
  if (!validCpuQuantity(form.cpu)) next.cpu = 'CPU 上限为正整数核或毫核，例如 16 或 500m。'
  if (!validMemoryQuantity(form.memory)) next.memory = '内存上限为正整数，可带 Ki/Mi/Gi/Ti，例如 64Gi。'
  const storageGib = boundedCount(form.storageGib, 1_048_576)
  if (storageGib === null) next.storageGib = '存储上限为 0–1048576 的整数 GiB。'
  if (boundedCount(form.gpu, 64) === null) next.gpu = 'GPU 上限为 0–64 的整数。'
  const vmCount = boundedCount(form.vmCount, 1024)
  if (vmCount === null) next.vmCount = 'VM 数量上限为 0–1024 的整数。'
  if (Object.keys(next).length > 0 || storageGib === null || vmCount === null) return { errors: next }
  return {
    body: {
      cpu: form.cpu,
      memory: form.memory,
      storageGib,
      gpu: form.gpu,
      vmCount,
      ...(canBind(pool) && bindingChange.value !== undefined ? { creditsAccountProjectId: bindingChange.value } : {}),
    },
  }
}

async function load() {
  if (loading.value || saving.value || pending.value) return
  loading.value = true
  outcome.value = null
  pools.value = { kind: 'loading', message: '加载资源池…' }
  try {
    const page = await collectCursorPages((cursor) => listPools({ query: { limit: 100, ...(cursor ? { cursor } : {}) } }))
    pools.value = page.items.length ? { kind: 'success', data: page.items } : { kind: 'empty' }
    selectFromRoute(page.items)
    await Promise.all([loadAllocation(), loadAccounts()])
  } catch (error) {
    pools.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'POOLS_LOAD_FAILED', '加载资源池失败。') }
  } finally {
    loading.value = false
  }
}

async function loadOrganizations() {
  try {
    const page = await collectCursorPages((cursor) => listOrganizations({ query: { limit: 100, ...(cursor ? { cursor } : {}) } }))
    organizations.value = page.items
  } catch {
    // Names are decoration: a failure only leaves the raw identifiers in the table.
    organizations.value = []
  }
}

async function loadProjects() {
  loadingProjects.value = true
  projectError.value = null
  try {
    const page = await collectCursorPages((cursor) => listPlatformProjects({ query: { limit: 100, ...(cursor ? { cursor } : {}) } }))
    projects.value = page.items
  } catch (error) {
    projectError.value = diagnosticFromError(error, 'POOL_PROJECTS_FAILED', '读取账户项目失败。仍可保存上限，不会修改绑定。')
  } finally {
    loadingProjects.value = false
  }
}

async function loadUsage() {
  const organizationId = usageForm.organizationId
  if (!organizationId) {
    usageError.value = '请选择组织。'
    return
  }
  const range = usageWindow(usageForm.fromDay, usageForm.toDay)
  if ('error' in range) {
    usageError.value = range.error
    return
  }
  usageError.value = ''
  usageLoading.value = true
  usage.value = { kind: 'loading', message: '统计用量…' }
  try {
    const result = await getOrganizationUsage({
      path: { id: organizationId },
      query: { groupBy: usageForm.groupBy, from: range.from, to: range.to, limit: 200 },
    })
    if (result.error) {
      usage.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'ORG_USAGE_LOAD_FAILED', '统计组织用量失败。') }
      return
    }
    usage.value = result.data.items.length ? { kind: 'success', data: result.data.items } : { kind: 'empty' }
  } finally {
    usageLoading.value = false
  }
}

async function loadAccounts() {
  if (pools.value.kind !== 'success') {
    accounts.value = { kind: 'empty' }
    return
  }
  const bound = pools.value.data.filter((pool) => pool.creditsAccountProjectId)
  if (bound.length === 0) {
    accounts.value = { kind: 'empty' }
    return
  }
  accounts.value = { kind: 'loading', message: '加载 Credits 账户…' }
  try {
    const rows = await Promise.all(bound.map(async (pool): Promise<AccountRow> => {
      const projectId = pool.creditsAccountProjectId as string
      const result = await getProjectCreditAccount({ path: { projectId } })
      if (result.error) throw result.error
      const account: CreditAccount = result.data
      return { id: pool.id, poolLabel: `${KIND_LABEL[pool.kind]} · ${ownerLabel(pool)}`, projectId, balance: account.balance, spent: account.spent }
    }))
    accounts.value = { kind: 'success', data: rows }
  } catch (error) {
    accounts.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'POOL_ACCOUNTS_LOAD_FAILED', '加载 Credits 账户失败。') }
  }
}

function save() {
  const pool = selected.value
  if (!pool || saving.value || pending.value) return
  const checked = validate(pool)
  if ('errors' in checked) {
    errors.value = checked.errors
    return
  }
  errors.value = {}
  const { body } = checked
  if (body.creditsAccountProjectId !== undefined) {
    pending.value = {
      pool, body,
      description: `${KIND_LABEL[pool.kind]}「${ownerLabel(pool)}」版本 ${pool.revision}：${accountLabel(pool.creditsAccountProjectId)} → ${accountLabel(body.creditsAccountProjectId)}。同时保存表单中的上限。绑定影响计费资格，不会转移余额，不能撤销已入账的费用。`,
    }
    return
  }
  void persist(pool, body)
}

function confirmBinding() {
  const request = pending.value
  pending.value = null
  if (request && request.pool === selected.value) void persist(request.pool, request.body)
}

async function persist(pool: Pool, body: UpdatePool) {
  saving.value = true
  outcome.value = null
  try {
    const result = await updatePool({
      path: { id: pool.id },
      headers: { 'Idempotency-Key': idempotencyKey(), 'If-Match': ifMatch(pool.revision) },
      body,
    })
    if (result.error) throw result.error
    const updated = result.data
    if (pools.value.kind !== 'success') return
    pools.value.data[pools.value.data.indexOf(pool)] = updated
    if (selectedId.value !== pool.id) {
      await loadAccounts()
      return
    }
    fillForm(updated)
    if (body.creditsAccountProjectId !== undefined && (updated.creditsAccountProjectId ?? null) !== body.creditsAccountProjectId) {
      outcome.value = { kind: 'error', diagnostic: makeDiagnostic('POOL_BINDING_UNCHANGED', '服务端返回的账户绑定与请求不一致。请核对当前绑定及上限，联系管理员检查服务版本。') }
    } else {
      outcome.value = { kind: 'success', diagnostic: makeDiagnostic('POOL_UPDATED', `${KIND_LABEL[updated.kind]}已保存，版本 ${updated.revision}。`) }
    }
    await Promise.all([loadAllocation(), loadAccounts()])
  } catch (error) {
    if (selectedId.value !== pool.id) return
    const diagnostic = adminFailure(error, 'POOL_UPDATE_FAILED', '无法确认保存结果，请刷新核对；表单内容已保留。').diagnostic
    if (diagnostic.code === 'billing_account_required') diagnostic.nextStep = '计费已开启或预约开启。请先让其他池绑定余额为正的账户，或改绑至有余额的项目。'
    else if (diagnostic.code === 'conflict' || diagnostic.status === 412) diagnostic.nextStep = '版本冲突。请先记下改动，刷新并核对最新绑定和上限，再决定是否提交。'
    outcome.value = { kind: 'error', diagnostic }
  } finally {
    saving.value = false
  }
}

onMounted(() => {
  void loadOrganizations()
  void loadProjects()
  void load()
})
</script>

<style scoped>
.pool-list-header {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: var(--space-3);
}
.pool-allocations {
  display: grid;
  gap: var(--space-3);
}
</style>
