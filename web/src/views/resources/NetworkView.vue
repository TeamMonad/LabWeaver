<template>
  <div class="network-view">
    <header class="page-header">
      <h1>网络</h1>
      <p>附属网络让本项目的容器和 VM 在 Pod 网络之外多接一块网卡：子网是一个隔离的二层网段（无 NAT、不出网），在创建 VM 时选择接入；链路是两台机器之间的点对点网段，平台自动分配地址。网卡在机器下一次启动时出现，运行中的机器需要先停止再启动。</p>
    </header>
    <section v-if="!canWrite" class="md-card form-card" aria-label="只读">
      <p class="hint" data-testid="network-readonly">你{{ isOrgAdmin(role) ? '以组织管理员身份访问当前项目' : '在当前项目中是 viewer' }}，只能查看网络和拓扑，不能创建或删除网络。</p>
    </section>
    <section v-else class="md-card form-card" aria-labelledby="subnet-create-title">
      <h2 id="subnet-create-title">创建子网</h2>
      <DiagnosticBanner v-if="optionsDiagnostic" :diagnostic="optionsDiagnostic" @retry="loadCluster" />
      <form class="subnet-form" novalidate @submit.prevent="submitSubnet">
        <div class="grid">
          <label class="field">
            <span class="field-label">网段（CIDR）</span>
            <input v-model.trim="subnetForm.cidr" class="text-input mono" :placeholder="SUBNET_PLACEHOLDER" data-testid="subnet-cidr" />
            <span v-if="subnetErrors.cidr" class="field-error" data-testid="subnet-error-cidr">{{ subnetErrors.cidr }}</span>
          </label>
          <label class="field">
            <span class="field-label">网关（可选）</span>
            <input v-model.trim="subnetForm.gateway" class="text-input mono" placeholder="默认为第一个可用地址" data-testid="subnet-gateway" />
            <span v-if="subnetErrors.gateway" class="field-error" data-testid="subnet-error-gateway">{{ subnetErrors.gateway }}</span>
          </label>
          <label class="field">
            <span class="field-label">DNS 服务器（可选）</span>
            <input v-model.trim="subnetForm.dns" class="text-input mono" placeholder="192.168.100.53" data-testid="subnet-dns" />
            <span v-if="subnetErrors.dns" class="field-error" data-testid="subnet-error-dns">{{ subnetErrors.dns }}</span>
          </label>
        </div>
        <fieldset class="field">
          <legend class="field-label">静态路由（可选）</legend>
          <div v-for="row in subnetForm.routes" :key="row.key" class="row-editor">
            <input v-model.trim="row.destination" class="text-input mono" placeholder="目的网段，如 192.168.200.0/24" aria-label="目的网段" :data-testid="`subnet-route-destination-${row.key}`" />
            <input v-model.trim="row.gateway" class="text-input mono" placeholder="下一跳，如 192.168.100.10" aria-label="下一跳" :data-testid="`subnet-route-gateway-${row.key}`" />
            <button type="button" class="text-button small" @click="removeRoute(row.key)">删除</button>
            <span v-if="subnetErrors.routes?.[row.key]" class="field-error row-error" :data-testid="`subnet-error-route-${row.key}`">{{ subnetErrors.routes[row.key] }}</span>
          </div>
          <div><button type="button" class="text-button small" data-testid="subnet-add-route" @click="subnetForm.routes.push(routeRow())">添加路由</button></div>
          <span class="hint">经子网内某台机器（下一跳）转发到其他网段，例如路由实验。不能添加默认路由。</span>
        </fieldset>
        <p class="hint">可用 192.168.0.0/16（192.168.252.0/22 留给链路）或 172.16.0.0/12 中的网段；不能与集群、节点网段或本项目其他网络重叠。</p>
        <div class="actions">
          <button type="submit" class="filled-button" :disabled="submitting || !clusterId" data-testid="subnet-submit">创建子网</button>
        </div>
        <DiagnosticBanner v-if="subnetDiagnostic" :diagnostic="subnetDiagnostic" />
      </form>
    </section>
    <OperationTracker v-if="operation" :status-url="operation.statusUrl" :label="operation.label" @done="onOperationDone" />
    <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" />
    <section class="md-card form-card" aria-labelledby="topology-title">
      <div class="list-header">
        <h2 id="topology-title">拓扑</h2>
        <button type="button" class="text-button small" @click="load()">刷新</button>
      </div>
      <p class="hint" data-testid="topology-legend">上排是本项目的容器和 VM，下排是子网。实线是链路，虚线是机器接入子网的网卡。<template v-if="canWrite">从一台机器拖一条线到另一台机器即可新建链路；点击子网或链路查看详情和删除。</template></p>
      <p v-if="connectHint" class="hint warning-text" role="status" data-testid="topology-connect-hint">{{ connectHint }}</p>
      <NetworkTopology :topology="topology" :editable="canWrite" @connect="onConnect" @select="onSelect" />
      <div v-if="selected" class="selected md-card-filled" data-testid="network-selected">
        <div class="list-header">
          <h3>{{ networkKindLabel(selected) }} <code>{{ shortId(selected.resourceId) }}</code></h3>
          <button type="button" class="text-button small" @click="selectedId = null">关闭</button>
        </div>
        <p>{{ networkDetail(selected) }}</p>
        <dl v-if="selectedSubnet" class="subnet-facts">
          <div><dt>网段 CIDR</dt><dd><code>{{ selectedSubnet.cidr }}</code></dd></div>
          <div v-if="selectedSubnet.gateway"><dt>网关</dt><dd><code>{{ selectedSubnet.gateway }}</code></dd></div>
          <div v-if="selectedSubnet.dns?.length"><dt>DNS</dt><dd><code>{{ selectedSubnet.dns.join(', ') }}</code></dd></div>
          <div v-if="selectedSubnet.routes?.length"><dt>静态路由</dt><dd><code>{{ selectedSubnet.routes.map((r) => `${r.destination} -> ${r.gateway}`).join('；') }}</code></dd></div>
        </dl>
        <div v-if="canWrite && (networkDeletable(selected) || deleteRetryable(selected, operation?.deleteOf))" class="actions">
          <button v-if="networkDeletable(selected)" type="button" class="outlined-button small danger-button" :disabled="Boolean(operation)" data-testid="network-selected-delete" @click="pendingDelete = selected">删除</button>
          <button v-else type="button" class="outlined-button small danger-button" :disabled="Boolean(operation)" data-testid="network-selected-delete-retry" @click="runDelete(selected)">重试删除</button>
        </div>
      </div>
    </section>
    <section v-if="inUse" class="md-card form-card in-use" role="alert" aria-labelledby="network-in-use-title" data-testid="network-in-use">
      <h2 id="network-in-use-title">{{ networkKindLabel(inUse.network) }} {{ inUse.network ? shortId(inUse.network.resourceId) : '' }} 仍在使用中，未删除</h2>
      <p>{{ inUse.network && linkOf(inUse.network) ? '链路的两端仍在运行。先停止下列机器，再删除链路；删除后机器下次启动时不再有这块网卡。' : '下列机器的网卡仍接入这个子网。先删除这些机器（或不再接入该子网的方式重建），再删除子网。' }}</p>
      <ul class="in-use-list">
        <li v-for="id in inUse.ids" :key="id">
          <RouterLink v-if="computeById.get(id)?.kind === 'vm'" :to="{ path: `/resources/vms/${id}`, query: { projectId } }">VM <code>{{ id }}</code></RouterLink>
          <span v-else>{{ computeById.get(id)?.kind === 'container' ? '容器' : '资源' }} <code>{{ id }}</code></span>
          <span class="hint">（{{ statusLabel(computeById.get(id)?.status) }}）</span>
        </li>
      </ul>
      <div><button type="button" class="text-button small" @click="inUse = null">知道了</button></div>
    </section>
    <section aria-labelledby="network-list-title">
      <div class="list-header">
        <h2 id="network-list-title">网络列表</h2>
      </div>
      <AsyncStateView :state="networks" empty-text="当前项目还没有附属网络。" @retry="load()">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="data" aria-label="网络列表">
            <template #resourceId="{ row }"><code :title="row.resourceId">{{ shortId(row.resourceId) }}</code></template>
            <template #kind="{ row }">{{ networkKindLabel(row) }}</template>
            <template #detail="{ row }">{{ networkDetail(row) }}</template>
            <template #status="{ row }"><GcpStatusPill :state="row.status" :label="statusLabel(row.status)" size="sm" /></template>
            <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
            <template #actions="{ row }">
              <button v-if="canWrite && networkDeletable(row)" type="button" class="text-button small error" :disabled="Boolean(operation)" :data-testid="`network-delete-${row.resourceId}`" @click="pendingDelete = row">删除</button>
              <button v-else-if="canWrite && deleteRetryable(row, operation?.deleteOf)" type="button" class="text-button small error" :disabled="Boolean(operation)" :data-testid="`network-delete-retry-${row.resourceId}`" @click="runDelete(row)">重试删除</button>
            </template>
          </DataTable>
        </template>
      </AsyncStateView>
    </section>
    <FormDialog :open="linkDraft !== null" title="新建链路" :busy="submitting" @close="closeLink">
      <form v-if="linkDraft" id="link-form" class="dialog-form" novalidate @submit.prevent="submitLink">
        <label v-for="(endpoint, index) in linkDraft.endpoints" :key="endpoint.resourceId" class="field">
          <span class="field-label">{{ endpointLabel(endpoint.resourceId) }} 上的网卡名</span>
          <input v-model.trim="endpoint.interfaceName" class="text-input mono" :data-testid="`link-interface-${index}`" />
          <span v-if="linkErrors[index]" class="field-error" :data-testid="`link-error-${index}`">{{ linkErrors[index] }}</span>
        </label>
        <div class="diff" data-testid="link-diff">
          <p class="field-label">提交后的变化</p>
          <p>新增一条点对点链路，平台从 192.168.252.0/22 中分配一个 /29 网段，两端各得到一个地址。</p>
          <p>需要重启的资源（链路网卡在下次启动时生效）：</p>
          <ul>
            <li v-for="entry in diff" :key="entry.resourceId" :data-testid="`link-diff-${entry.resourceId}`">
              {{ entry.kind === 'vm' ? 'VM' : '容器' }} <code>{{ shortId(entry.resourceId) }}</code> 新增网卡 <code>{{ entry.interfaceName }}</code>：{{ entry.running ? '正在运行，需要停止后再启动才会出现。' : '已停止，下次启动时出现。' }}
            </li>
          </ul>
        </div>
      </form>
      <DiagnosticBanner v-if="linkDiagnostic" :diagnostic="linkDiagnostic" />
      <template #actions>
        <button type="button" class="text-button" :disabled="submitting" @click="closeLink">取消</button>
        <button type="submit" form="link-form" class="filled-button" :disabled="submitting" data-testid="link-submit">创建链路</button>
      </template>
    </FormDialog>
    <ConfirmDialog
      :open="pendingDelete !== null"
      :title="`删除${pendingDelete ? networkKindLabel(pendingDelete) : ''}？`"
      :description="pendingDelete ? `${networkDetail(pendingDelete)}。仍有机器使用时平台会拒绝删除：链路要先停止两端机器，子网要先删除接入它的机器。` : ''"
      confirm-text="删除"
      severity="error"
      @confirm="confirmDelete"
      @cancel="pendingDelete = null"
    />
  </div>
</template>
<script setup lang="ts">
import { computed, defineAsyncComponent, ref, shallowRef, watch } from 'vue'
import { RouterLink } from 'vue-router'
import { createResource, deleteResource, listClusters, listResources } from '@labweaver/client-sdk'
import type { Resource, ResourceKind } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import OperationTracker from '@/components/common/OperationTracker.vue'
const NetworkTopology = defineAsyncComponent(() => import('@/components/resources/NetworkTopology.vue'))
import { useProjects } from '@/composables/useProjects'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, extractProblemDetails, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { collectCursorPages } from '@/utils/cursorPagination'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import {
  SUBNET_PLACEHOLDER,
  buildTopology,
  connectableEndpoints,
  emptySubnetForm,
  interfacesInUse,
  linkDiff,
  linkDraftErrors,
  linkOf,
  networkCreateBody,
  networkDeletable,
  networkInUseIds,
  routeRow,
  subnetOf,
  subnetProblemField,
  suggestInterfaceName,
  validateSubnetForm,
  type LinkDraft,
  type SubnetErrors,
  type SubnetForm,
} from '@/utils/networks'
import { canMutate, isOrgAdmin } from '@/utils/projectAccess'
import { deleteIncomplete, deleteRetryable } from '@/utils/resourceDelete'
import type { StatusSnapshot } from '@/utils/statusUrl'
const STATUS_LABEL: Record<string, string> = {
  creating: '创建中',
  ready: '运行中',
  stopped: '已停止',
  deleting: '删除中',
  deleted: '已删除',
  failed: '失败',
}
const projects = useProjects()
const projectId = computed(() => projects.selectedProjectId)
const role = computed(() => projects.selectedProject?.effectiveRole ?? null)
const canWrite = computed(() => canMutate(role.value))
const networks = ref<AsyncState<Resource[]>>({ kind: 'idle' })
const compute = ref<Resource[]>([])
const clusterId = ref<string | null>(null)
const optionsDiagnostic = ref<DiagnosticViewModel | null>(null)
const subnetForm = ref<SubnetForm>(emptySubnetForm())
const subnetErrors = ref<SubnetErrors>({})
const subnetDiagnostic = ref<DiagnosticViewModel | null>(null)
const submitting = ref(false)
const operation = ref<{ statusUrl: string; label: string; deleteOf?: string } | null>(null)
const actionDiagnostic = ref<DiagnosticViewModel | null>(null)
const linkDraft = ref<LinkDraft | null>(null)
const linkErrors = ref<[string | null, string | null]>([null, null])
const linkDiagnostic = ref<DiagnosticViewModel | null>(null)
const connectHint = ref('')
const selectedId = ref<string | null>(null)
const pendingDelete = shallowRef<Resource | null>(null)
const inUse = shallowRef<{ network: Resource | null; ids: string[] } | null>(null)
const columns: DataTableColumn[] = [
  { key: 'resourceId', title: '网络' },
  { key: 'kind', title: '类型' },
  { key: 'detail', title: '内容' },
  { key: 'status', title: '状态' },
  { key: 'createdAt', title: '创建时间' },
  { key: 'actions', title: '操作' },
]
const networkList = computed(() => (networks.value.kind === 'success' ? networks.value.data : []))
const computeById = computed(() => new Map(compute.value.map((resource) => [resource.resourceId, resource])))
const shortEndpointId = (id: string) => (id.length <= 10 ? id : `${id.slice(0, 4)}…${id.slice(-4)}`)
const topology = computed(() => buildTopology(compute.value, networkList.value, shortEndpointId))
const links = computed(() => networkList.value.filter((network) => linkOf(network) !== null))
const selected = computed(() => networkList.value.find((network) => network.resourceId === selectedId.value) ?? null)
const selectedSubnet = computed(() => (selected.value ? subnetOf(selected.value) : null))
const diff = computed(() => (linkDraft.value ? linkDiff(linkDraft.value, compute.value) : []))
const transitional = computed(() => [...networkList.value, ...compute.value].some((resource) => resource.status === 'creating' || resource.status === 'deleting'))
useVisiblePolling(() => load(true), transitional)
function statusLabel(status: string | undefined): string {
  return status ? STATUS_LABEL[status] ?? status : '未知'
}
function networkKindLabel(network: Resource | null): string {
  if (!network) return '网络'
  return linkOf(network) ? '链路' : '子网'
}
function endpointLabel(id: string): string {
  const resource = computeById.value.get(id)
  return `${resource?.kind === 'vm' ? 'VM' : '容器'} ${shortEndpointId(id)}`
}
function networkDetail(network: Resource): string {
  const subnet = subnetOf(network)
  if (subnet) {
    const extra = [subnet.gateway ? `网关 ${subnet.gateway}` : '', subnet.dns?.length ? `DNS ${subnet.dns.join(', ')}` : '', subnet.routes?.length ? `${subnet.routes.length} 条路由` : ''].filter(Boolean)
    return `子网 ${subnet.cidr}${extra.length ? `（${extra.join('，')}）` : ''}`
  }
  const link = linkOf(network)
  if (link) return link.endpoints.map((endpoint) => `${endpointLabel(endpoint.resourceId)}:${endpoint.interfaceName}`).join(' ↔ ')
  return '—'
}
function listKind(project: string, kind: ResourceKind) {
  return collectCursorPages((cursor) => listResources({ query: { projectId: project, kind, limit: 200, ...(cursor ? { cursor } : {}) } }))
}
async function load(quiet = false) {
  const project = projectId.value
  if (!project) return
  if (!quiet) networks.value = { kind: 'loading', message: '加载网络…' }
  try {
    const [networkPage, containerPage, vmPage] = await Promise.all([listKind(project, 'network'), listKind(project, 'container'), listKind(project, 'vm')])
    if (project !== projectId.value) return
    compute.value = [...containerPage.items, ...vmPage.items]
    networks.value = networkPage.items.length > 0 ? { kind: 'success', data: networkPage.items } : { kind: 'empty' }
  } catch (error) {
    if (!quiet) networks.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'NETWORK_LIST_FAILED', '加载网络失败。') }
  }
}
async function loadCluster() {
  optionsDiagnostic.value = null
  const result = await listClusters({ query: { limit: 50 } })
  if (result.error) {
    optionsDiagnostic.value = diagnosticFromError(result.error, 'NETWORK_CLUSTER_FAILED', '加载集群失败，暂时不能创建子网。')
    return
  }
  clusterId.value = result.data.items[0]?.id ?? null
  if (!clusterId.value) optionsDiagnostic.value = diagnosticFromError(null, 'NETWORK_CLUSTER_MISSING', '平台没有登记集群，暂时不能创建子网。', false)
}
function removeRoute(key: number) {
  subnetForm.value.routes = subnetForm.value.routes.filter((row) => row.key !== key)
}
async function submitSubnet() {
  subnetDiagnostic.value = null
  const project = projectId.value
  const cluster = clusterId.value
  const result = validateSubnetForm(subnetForm.value)
  if ('errors' in result) {
    subnetErrors.value = result.errors
    return
  }
  subnetErrors.value = {}
  if (!project || !cluster) return
  submitting.value = true
  try {
    const created = await createResource({ headers: { 'Idempotency-Key': idempotencyKey() }, body: networkCreateBody(project, cluster, result.spec) })
    if (created.error) {
      const failure = adminFailure(created.error, 'SUBNET_CREATE_FAILED', '创建子网失败；表单内容已保留。').diagnostic
      const problem = extractProblemDetails(created.error)
      const field = problem ? subnetProblemField(problem.diagnosticCode, problem.detail) : null
      if (field === 'cidr' && problem?.diagnosticCode === 'conflict') subnetErrors.value = { cidr: `与本项目已有网络的网段重叠，请换一个网段。（${problem.detail}）` }
      else if (field && field !== 'routes') subnetErrors.value = { [field]: failure.message }
      else subnetDiagnostic.value = failure
      return
    }
    operation.value = { statusUrl: created.data.statusUrl, label: '创建子网' }
    subnetForm.value = emptySubnetForm()
    void load(true)
  } finally {
    submitting.value = false
  }
}
function onConnect(source: string, target: string) {
  connectHint.value = ''
  if (!canWrite.value) return
  if (!connectableEndpoints(topology.value, source, target)) {
    connectHint.value = source === target
      ? '链路需要连接两台不同的机器。'
      : '链路只能连接两台容器或 VM。接入子网请在创建 VM 时在“网卡”中选择该子网。'
    return
  }
  const endpoint = (id: string) => {
    const resource = computeById.value.get(id)
    return { resourceId: id, interfaceName: suggestInterfaceName(resource ? interfacesInUse(resource, links.value) : new Set()) }
  }
  linkErrors.value = [null, null]
  linkDiagnostic.value = null
  linkDraft.value = { endpoints: [endpoint(source), endpoint(target)] }
}
function closeLink() {
  if (submitting.value) return
  linkDraft.value = null
}
async function submitLink() {
  const draft = linkDraft.value
  const project = projectId.value
  if (!draft || !project) return
  linkDiagnostic.value = null
  linkErrors.value = linkDraftErrors(draft, compute.value, links.value)
  if (linkErrors.value.some(Boolean)) return
  const cluster = computeById.value.get(draft.endpoints[0].resourceId)?.clusterId ?? clusterId.value
  if (!cluster) return
  submitting.value = true
  try {
    const spec = { link: { endpoints: [{ ...draft.endpoints[0] }, { ...draft.endpoints[1] }] as LinkDraft['endpoints'] } }
    const created = await createResource({ headers: { 'Idempotency-Key': idempotencyKey() }, body: networkCreateBody(project, cluster, spec) })
    if (created.error) {
      linkDiagnostic.value = adminFailure(created.error, 'LINK_CREATE_FAILED', '创建链路失败；表单内容已保留。').diagnostic
      return
    }
    operation.value = { statusUrl: created.data.statusUrl, label: '创建链路' }
    linkDraft.value = null
    void load(true)
  } finally {
    submitting.value = false
  }
}
function onSelect(networkId: string) {
  selectedId.value = networkId
}
function confirmDelete() {
  const network = pendingDelete.value
  pendingDelete.value = null
  if (network) void runDelete(network)
}
async function runDelete(network: Resource) {
  actionDiagnostic.value = null
  inUse.value = null
  const result = await deleteResource({ path: { id: network.resourceId }, headers: { 'Idempotency-Key': idempotencyKey() } })
  if (result.error) {
    const problem = extractProblemDetails(result.error)
    if (problem?.diagnosticCode === 'network_in_use') {
      inUse.value = { network, ids: networkInUseIds(problem.detail ?? '') }
      return
    }
    actionDiagnostic.value = adminFailure(result.error, 'NETWORK_DELETE_FAILED', '删除网络失败。').diagnostic
    return
  }
  if (selectedId.value === network.resourceId) selectedId.value = null
  operation.value = { statusUrl: result.data.statusUrl, label: `删除${networkKindLabel(network)}`, deleteOf: network.resourceId }
  void load(true)
}
function onOperationDone(snapshot: StatusSnapshot) {
  const done = operation.value
  operation.value = null
  if (!snapshot.succeeded) {
    actionDiagnostic.value = done?.deleteOf
      ? deleteIncomplete(snapshot.result, 'NETWORK_DELETE_INCOMPLETE', `${done.label}未完成。`)
      : diagnosticFromError(snapshot.result, 'NETWORK_OPERATION_FAILED', `${done?.label ?? '操作'}未完成。`, false)
  }
  void load(true)
}
watch(projectId, () => {
  operation.value = null
  selectedId.value = null
  inUse.value = null
  void load()
  if (canWrite.value) void loadCluster()
}, { immediate: true })
watch(canWrite, (writable) => { if (writable && !clusterId.value) void loadCluster() })
</script>
<style scoped>
.network-view {
  display: grid;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}
.form-card { display: grid; gap: var(--space-3); padding: var(--space-5); }
.subnet-form, .dialog-form, .diff { display: grid; gap: var(--space-3); }
.subnet-form { max-width: 880px; }
.grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(200px, 1fr)); gap: var(--space-3); }
.field { display: grid; gap: var(--space-1); border: none; }
.field-error, .warning-text { color: var(--md-sys-color-error); font: var(--md-sys-body-small); }
.row-editor {
  display: grid;
  grid-template-columns: 1fr 1fr auto;
  gap: var(--space-2);
  align-items: center;
}
.row-error { grid-column: 1 / -1; }
.actions, .list-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}
.list-header { justify-content: space-between; }
.selected { display: grid; gap: var(--space-2); padding: var(--space-3) var(--space-4); }
.selected h3 { font: var(--md-sys-title-small); }
.in-use { border: 1px solid var(--md-sys-color-error); }
.in-use-list, .diff ul { display: grid; gap: var(--space-1); padding-left: var(--space-4); }
.subnet-facts { display: grid; grid-template-columns: repeat(auto-fill, minmax(200px, 1fr)); gap: var(--space-2); margin-top: var(--space-2); font: var(--md-sys-body-small); }
.subnet-facts dt { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-label-medium); }
</style>
