<template>
  <div class="vm-list-view">
    <header class="page-header">
      <h1>虚拟机</h1>
      <p>需要内核、特权或完整操作系统的实验使用 VM。系统盘从镜像目录中的 VM 磁盘克隆；VM 可以通过 VNC、串口控制台或 <code>lw vm ssh</code> 访问。停止后不计算资源，系统盘保留，删除后系统盘一并删除且不可恢复。</p>
    </header>
    <section v-if="!canWrite" class="md-card form-card" aria-label="只读">
      <p v-if="isOrgAdmin(role)" class="hint" data-testid="vm-readonly">你以组织管理员身份访问当前项目：可以查看 VM、停止 VM、打开 VNC/串口控制台和建立隧道，不能创建、启动或删除 VM。</p>
      <p v-else class="hint" data-testid="vm-readonly">你在当前项目中是 viewer，只能查看 VM，不能创建、启停或打开控制台。</p>
    </section>
    <section v-else class="md-card form-card" aria-labelledby="vm-create-title">
      <h2 id="vm-create-title">创建 VM</h2>
      <DiagnosticBanner v-if="optionsDiagnostic" :diagnostic="optionsDiagnostic" @retry="loadOptions" />
      <form class="vm-form" novalidate @submit.prevent="submit">
        <label class="field">
          <span class="field-label">镜像（VM 磁盘）</span>
          <AppSelect v-model="form.imageId" aria-label="VM 磁盘镜像" aria-describedby="vm-access-hint" data-testid="vm-image">
            <option value="" disabled>选择镜像</option>
            <option v-for="option in imageOptions" :key="option.image.imageId" :value="option.image.imageId" :disabled="option.reason !== null">{{ option.image.name }}{{ option.image.sizeBytes ? `（${formatBytes(option.image.sizeBytes)}）` : '' }}{{ option.reason ? `（不可用：${option.reason}）` : '' }}</option>
          </AppSelect>
          <span v-if="images.length === 0 && !optionsDiagnostic" class="hint">还没有可用的 VM 磁盘镜像，请联系平台管理员导入。</span>
          <span v-else-if="images.some(lxcVmDisk)" class="hint" data-testid="vm-image-lxc-hint">标注“不可用”的镜像来自 lxc-images：{{ LXC_VM_DISK_REASON }}。</span>
          <span v-if="images.some(courseVmDisk)" class="hint" data-testid="vm-image-course-hint">标注“不可用”的课程路由实验磁盘：{{ COURSE_VM_DISK_REASON }}。</span>
          <span v-if="errors.imageId" class="field-error" data-testid="vm-error-imageId">{{ errors.imageId }}</span>
        </label>
        <fieldset class="field ssh-settings">
          <legend class="field-label">SSH 登录</legend>
          <div id="vm-access-hint" aria-live="polite">
            <VmSshAccess v-if="access" :access="access" />
            <p v-else class="hint">选择镜像后可查看登录用户和公钥更新方式。</p>
          </div>
          <p class="hint">请在<RouterLink to="/account/ssh-keys" target="_blank" rel="noopener">个人设置 → SSH 公钥（新窗口）</RouterLink>登记 <code>.pub</code> 公钥。私钥只留在本机，切勿上传。账号登记不代表项目或 VM 已同步。</p>
          <div class="actions">
            <span v-if="keys.kind === 'success'" class="hint">我的账号已登记 {{ keys.data.length }} 把公钥。</span>
            <span v-else-if="keys.kind === 'empty'">你的账号还没有公钥。如需 SSH 登录，请先登记再创建 VM。</span>
            <span v-else-if="keys.kind === 'error'" class="field-error" role="status">未能读取账号公钥，请在个人设置中核实。{{ keys.diagnostic.message }}</span>
            <button type="button" class="text-button small" :disabled="keys.kind === 'loading' || submitting" @click="loadKeys">刷新我的公钥</button>
          </div>
          <details v-if="access?.mode === 'cloud-init' && keys.kind === 'success'">
            <summary>额外写入我的公钥（可选，已选 {{ selectedKeys.length }} 把）</summary>
            <p class="hint">刚登记、尚未同步到项目的公钥，可按指纹勾选后随这台 VM 一次性写入（最多 32 把）。不勾选不会排除项目已同步的公钥。</p>
            <label v-for="key in keys.data" :key="key.id" class="checkbox">
              <input v-model="selectedKeys" type="checkbox" name="extraKeys" :value="key.id" :disabled="submitting || (selectedKeys.length >= 32 && !selectedKeys.includes(key.id))" />
              <span>{{ key.algorithm }} <code>{{ key.fingerprint }}</code></span>
            </label>
          </details>
        </fieldset>
        <div class="grid">
          <label class="field">
            <span class="field-label">vCPU</span>
            <input v-model.trim="form.cpu" class="text-input" inputmode="numeric" data-testid="vm-cpu" />
            <span v-if="errors.cpu" class="field-error" data-testid="vm-error-cpu">{{ errors.cpu }}</span>
          </label>
          <label class="field">
            <span class="field-label">内存</span>
            <input v-model.trim="form.memory" class="text-input mono" data-testid="vm-memory" />
            <span v-if="errors.memory" class="field-error" data-testid="vm-error-memory">{{ errors.memory }}</span>
          </label>
          <label class="field">
            <span class="field-label">系统盘（GiB）</span>
            <input v-model.trim="form.systemDiskGiB" class="text-input" inputmode="numeric" data-testid="vm-disk" />
            <span v-if="errors.systemDiskGiB" class="field-error" data-testid="vm-error-systemDiskGiB">{{ errors.systemDiskGiB }}</span>
          </label>
          <label class="field">
            <span class="field-label">节点分组</span>
            <AppSelect v-model="form.nodeGroup" aria-label="节点分组" data-testid="vm-node-group">
              <option value="">不限分组</option>
              <option v-for="group in nodeGroups" :key="group.name" :value="group.name">{{ group.name }}</option>
            </AppSelect>
            <span v-if="errors.nodeGroup" class="field-error" data-testid="vm-error-nodeGroup">{{ errors.nodeGroup }}</span>
          </label>
          <label class="field">
            <span class="field-label">出网策略</span>
            <AppSelect v-model="form.egressPolicy" aria-label="出网策略" data-testid="vm-egress">
              <option value="" disabled>选择出网策略</option>
              <option v-for="policy in egressPolicies" :key="policy.name" :value="policy.name">{{ policy.name }}（{{ MODE_LABEL[policy.mode] }}）</option>
            </AppSelect>
            <span v-if="errors.egressPolicy" class="field-error" data-testid="vm-error-egressPolicy">{{ errors.egressPolicy }}</span>
          </label>
        </div>
        <fieldset class="field">
          <legend class="field-label">网卡</legend>
          <span class="hint">第一块网卡始终接入 Pod 网络，出网按所选策略控制。可以再接入本项目的子网（桥接，无 NAT 和出网）。链路不在这里选择：在“网络”页的拓扑中连接两台机器，链路网卡在下次启动时自动出现。</span>
          <label v-for="network in networks" :key="network.resourceId" class="checkbox">
            <input v-model="form.networks" type="checkbox" :value="network.resourceId" :data-testid="`vm-network-${network.resourceId}`" />
            <span>子网 <code>{{ subnetOf(network)?.cidr }}</code>（<code>{{ shortId(network.resourceId) }}</code>）</span>
          </label>
          <span v-if="networks.length === 0" class="hint">本项目还没有可用的子网，可在“网络”页创建。</span>
        </fieldset>
        <label v-if="passthroughAvailable.length > 0" class="checkbox" data-testid="vm-gpu-row">
          <input v-model="form.gpuPassthrough" type="checkbox" data-testid="vm-gpu" />
          <span>直通一块 GPU（{{ passthroughAvailable.join('、') }}）。需要在 VM 内安装 NVIDIA 驱动。</span>
        </label>
        <span v-if="errors.gpuPassthrough" class="field-error" data-testid="vm-error-gpuPassthrough">{{ errors.gpuPassthrough }}</span>
        <label class="checkbox">
          <input v-model="form.start" type="checkbox" />
          <span>创建后立即启动</span>
        </label>
        <div class="actions">
          <button type="submit" class="filled-button" :disabled="submitting || !clusterId" data-testid="vm-submit">创建 VM</button>
        </div>
        <DiagnosticBanner v-if="submitDiagnostic" :diagnostic="submitDiagnostic" />
      </form>
      <div v-if="creating" class="creating">
        <OperationTracker :status-url="creating" label="创建 VM" @done="onCreated" />
      </div>
    </section>
    <section aria-labelledby="vm-list-title">
      <div class="list-header">
        <h2 id="vm-list-title">VM 列表</h2>
        <button type="button" class="text-button small" @click="load()">刷新</button>
      </div>
      <AsyncStateView :state="vms" empty-text="当前项目还没有 VM。" @retry="load()">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="data" aria-label="VM 列表" interactive @row-click="open">
            <template #resourceId="{ row }">
              <RouterLink :to="detailLink(row)" @click.stop><code>{{ shortId(row.resourceId) }}</code></RouterLink>
            </template>
            <template #status="{ row }">
              <span class="state-cell">
                <GcpStatusPill :state="row.status" :label="vmStateLabel(row)" size="sm" />
                <VmQuotaReason v-if="vmWaitingForQuota(row)" :message="row.observation?.message" :role="role" />
              </span>
            </template>
            <template #spec="{ row }">{{ specLabel(row) }}</template>
            <template #node="{ row }">{{ row.observation?.nodeName ?? '—' }}</template>
            <template #ips="{ row }"><code>{{ row.observation?.ipAddresses?.join(', ') || '—' }}</code></template>
            <template #gpu="{ row }">{{ vmGpuLabel(row) }}</template>
            <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
          </DataTable>
          <div v-if="nextCursor" class="load-more">
            <button type="button" class="outlined-button small" :disabled="loadingMore" @click="loadMore">{{ loadingMore ? '加载中…' : '加载更多' }}</button>
          </div>
        </template>
      </AsyncStateView>
    </section>
  </div>
</template>
<script setup lang="ts">
import { computed, ref, shallowRef, watch } from 'vue'
import { RouterLink, useRouter } from 'vue-router'
import { createResource, listClusters, listEgressPolicySummaries, listImages, listNodeGroups, listResources, listSshKeys } from '@labweaver/client-sdk'
import type { EgressPolicySummary, Image, NodeGroup, Resource, SshKey } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import OperationTracker from '@/components/common/OperationTracker.vue'
import VmQuotaReason from '@/components/resources/VmQuotaReason.vue'
import VmSshAccess from '@/components/resources/VmSshAccess.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { useCursorList } from '@/composables/useCursorList'
import { useProjects } from '@/composables/useProjects'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, extractProblemDetails, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { collectCursorPages } from '@/utils/cursorPagination'
import { MODE_LABEL } from '@/utils/egress'
import { formatBytes, formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { canMutate, isOrgAdmin } from '@/utils/projectAccess'
import type { StatusSnapshot } from '@/utils/statusUrl'
import { courseVmDisk, COURSE_VM_DISK_REASON, emptyVmForm, imageSshAccess, lxcVmDisk, LXC_VM_DISK_REASON, passthroughGroups, validateVmForm, vmCreateBody, vmDiskReason, vmGpuLabel, vmProblemField, vmSpecOf, vmStateLabel, vmWaitingForQuota, type VmErrors, type VmForm } from '@/utils/vms'
import { attachableSubnets, subnetOf } from '@/utils/networks'
const router = useRouter()
const projects = useProjects()
const projectId = computed(() => projects.selectedProjectId)
const role = computed(() => projects.selectedProject?.effectiveRole ?? null)
const canWrite = computed(() => canMutate(role.value))
const form = ref<VmForm>(emptyVmForm())
const errors = ref<VmErrors>({})
const submitting = ref(false)
const submitDiagnostic = ref<DiagnosticViewModel | null>(null)
const creating = ref<string | null>(null)
const images = ref<Image[]>([])
const imageOptions = computed(() => images.value.map((image) => ({ image, reason: vmDiskReason(image) })))
const selectedImage = computed(() => images.value.find((item) => item.imageId === form.value.imageId) ?? null)
const access = computed(() => {
  const image = selectedImage.value
  return image && !vmDiskReason(image) ? imageSshAccess(image) : null
})
const keys = shallowRef<AsyncState<SshKey[]>>({ kind: 'idle' })
const selectedKeys = ref<string[]>([])
watch(() => form.value.imageId, () => { selectedKeys.value = [] })
const nodeGroups = ref<NodeGroup[]>([])
const egressPolicies = ref<EgressPolicySummary[]>([])
const networks = ref<Resource[]>([])
const clusterId = ref<string | null>(null)
const optionsDiagnostic = ref<DiagnosticViewModel | null>(null)
const passthroughAvailable = computed(() => passthroughGroups(nodeGroups.value, form.value.nodeGroup))
watch(passthroughAvailable, (groups) => { if (groups.length === 0) form.value.gpuPassthrough = false })
const columns: DataTableColumn[] = [
  { key: 'resourceId', title: 'VM' },
  { key: 'status', title: '状态' },
  { key: 'spec', title: '规格' },
  { key: 'node', title: '节点' },
  { key: 'ips', title: 'IP' },
  { key: 'gpu', title: 'GPU' },
  { key: 'createdAt', title: '创建时间' },
]
const { state: vms, nextCursor, loadingMore, load: loadList, loadMore } = useCursorList({
  fetchPage: (cursor) => listResources({ query: { projectId: projectId.value!, kind: 'vm', limit: 50, ...(cursor ? { cursor } : {}) } }),
  loadingMessage: '加载 VM…',
  loadErrorCode: 'VM_LIST_FAILED',
  loadErrorMessage: '加载 VM 失败。',
  moreErrorCode: 'VM_LIST_MORE_FAILED',
  moreErrorMessage: '加载更多 VM 失败。',
  onMoreError: (diagnostic) => { submitDiagnostic.value = diagnostic },
})
const transitional = computed(() => vms.value.kind === 'success' && vms.value.data.some((vm) => vm.status === 'creating' || vm.status === 'deleting'))
useVisiblePolling(() => load(true), transitional)
function specLabel(vm: Resource): string {
  const spec = vmSpecOf(vm)
  return spec ? `${spec.cpu} vCPU · ${spec.memory} · ${spec.systemDiskGiB} GiB` : '—'
}
async function load(quiet = false) {
  if (!projectId.value) return
  await loadList(quiet)
}
async function loadKeys() {
  keys.value = { kind: 'loading' }
  selectedKeys.value = []
  const result = await listSshKeys()
  if (result.error) {
    keys.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'SSH_KEYS_LOAD_FAILED', '请稍后重试。') }
    return
  }
  keys.value = result.data.length ? { kind: 'success', data: result.data } : { kind: 'empty' }
}
async function loadOptions() {
  const project = projectId.value
  if (!project) return
  optionsDiagnostic.value = null
  const [imageResult, groupResult, policyResult, clusterResult] = await Promise.all([
    listImages({ query: { kind: 'vm_disk', projectId: project } }),
    listNodeGroups(),
    listEgressPolicySummaries(),
    listClusters({ query: { limit: 50 } }),
  ])
  if (project !== projectId.value) return
  let failed: unknown = imageResult.error ?? groupResult.error ?? policyResult.error ?? clusterResult.error
  if (!imageResult.error) images.value = imageResult.data.items.filter((image) => image.status === 'ready')
  if (!groupResult.error) nodeGroups.value = groupResult.data.items
  if (!policyResult.error) {
    egressPolicies.value = policyResult.data.items
    if (!form.value.egressPolicy) {
      const preferred = egressPolicies.value.find((p) => p.name === 'public-web') ?? egressPolicies.value[0]
      if (preferred) form.value.egressPolicy = preferred.name
    }
  }
  if (!clusterResult.error) clusterId.value = clusterResult.data.items[0]?.id ?? null
  try {
    const attached = await collectCursorPages((cursor) => listResources({ query: { projectId: project, kind: 'network', limit: 200, ...(cursor ? { cursor } : {}) } }))
    if (project !== projectId.value) return
    networks.value = attachableSubnets(attached.items)
  } catch (error) {
    if (project !== projectId.value) return
    failed ??= error
  }
  if (failed) optionsDiagnostic.value = diagnosticFromError(failed, 'VM_OPTIONS_FAILED', '加载镜像、节点分组、出网策略或网络失败，选项可能不完整。')
  else if (!clusterId.value) optionsDiagnostic.value = diagnosticFromError(null, 'VM_CLUSTER_MISSING', '平台没有登记集群，暂时不能创建 VM。', false)
}
async function submit() {
  submitDiagnostic.value = null
  const project = projectId.value
  const cluster = clusterId.value
  // A disk that became unusable after it was picked (or a stale selection) must not
  // reach the API: the server refuses it and the form would only show a raw failure.
  const unusable = selectedImage.value ? vmDiskReason(selectedImage.value) : null
  if (unusable) {
    errors.value = { imageId: `该磁盘不可用于创建 VM：${unusable}。` }
    return
  }
  const result = validateVmForm(form.value)
  if ('errors' in result) {
    errors.value = result.errors
    return
  }
  errors.value = {}
  if (!project || !cluster) return
  // Let the backend resolve project membership. Only explicitly selected NoCloud
  // additions belong in the spec; never pin an account key on an agent-managed VM.
  if (access.value?.mode === 'cloud-init' && selectedKeys.value.length && keys.value.kind === 'success') {
    result.spec.sshAuthorizedKeys = keys.value.data.filter((key) => selectedKeys.value.includes(key.id)).map((key) => key.publicKey)
  }
  submitting.value = true
  try {
    const created = await createResource({ headers: { 'Idempotency-Key': idempotencyKey() }, body: vmCreateBody(project, cluster, result.spec) })
    if (created.error) {
      const failure = adminFailure(created.error, 'VM_CREATE_FAILED', '创建 VM 失败；表单内容已保留。')
      const problem = extractProblemDetails(created.error)
      const target = problem ? vmProblemField(problem.diagnosticCode, problem.detail) : null
      if (target) errors.value = { [target.field]: target.message ?? failure.diagnostic.message }
      else submitDiagnostic.value = failure.diagnostic
      return
    }
    creating.value = created.data.statusUrl
    form.value = { ...emptyVmForm(), egressPolicy: form.value.egressPolicy }
    void load()
  } finally {
    submitting.value = false
  }
}
function onCreated(snapshot: StatusSnapshot) {
  creating.value = null
  if (!snapshot.succeeded) submitDiagnostic.value = diagnosticFromError(snapshot.result, 'VM_CREATE_INCOMPLETE', '创建 VM 未完成。', false)
  void load()
}
function detailLink(vm: Pick<Resource, 'resourceId' | 'projectId'>) {
  return { path: `/resources/vms/${vm.resourceId}`, query: { projectId: vm.projectId } }
}
function open(vm: Resource) {
  void router.push(detailLink(vm))
}
watch(projectId, () => {
  creating.value = null
  images.value = []
  form.value = emptyVmForm()
  void load()
  if (canWrite.value) void loadOptions()
}, { immediate: true })
watch(canWrite, (writable) => { if (writable && !clusterId.value) void loadOptions() })
watch(canWrite, (writable) => { if (writable) void loadKeys() }, { immediate: true })
</script>
<style scoped>
.vm-list-view {
  display: grid;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}
.state-cell { display: grid; gap: var(--space-1); justify-items: start; }
.form-card { display: grid; gap: var(--space-3); padding: var(--space-5); }
.vm-form { display: grid; gap: var(--space-3); max-width: 880px; }
.grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(180px, 1fr)); gap: var(--space-3); }
/* A selected disk label, a long hint or a code token must wrap or ellipsize
   inside the field, never widen the form column. */
.field { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--space-1); border: none; min-inline-size: 0; overflow-wrap: anywhere; }
.ssh-settings { min-inline-size: 0; overflow-wrap: anywhere; }
.ssh-settings summary { cursor: pointer; font: var(--md-sys-body-medium); padding-block: var(--space-1); }
.ssh-settings .checkbox { padding-block: var(--space-2); font: var(--md-sys-body-small); }
.checkbox, .actions, .list-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}
.list-header { justify-content: space-between; margin-bottom: var(--space-3); }
/* On a phone the label wraps inside its row instead of dropping under the box. */
.checkbox { flex-wrap: nowrap; }
.checkbox > span { min-inline-size: 0; }
</style>
