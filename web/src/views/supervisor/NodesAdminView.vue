<template>
  <div class="nodes-admin-view">
    <header class="page-header">
      <h1>节点与 GPU</h1>
      <p>每个节点只属于一个分组，规格、VM 和任务通过分组选择节点。P40 等设备插件 GPU 可以在独占和时间片之间切换；V100 固定为 VM 直通。切换 GPU 模式前必须先删除正在使用该节点 GPU 的工作负载。</p>
    </header>
    <div class="list-header">
      <h2>节点</h2>
      <button type="button" class="text-button small" :disabled="saving || maintaining || nodes.kind === 'loading'" @click="load">刷新</button>
    </div>
    <AsyncStateView :state="nodes" empty-text="集群中没有节点。" @retry="load">
      <template #success="{ data }">
        <DiagnosticBanner v-if="denied" :diagnostic="denied" :retryable="false" />
        <p v-if="!writable" class="md-card readonly-note" role="status" data-testid="nodes-readonly">
          本环境只读：节点维护、分组和 GPU 模式由
          <strong>{{ adminStage ?? '（未指定）' }}</strong>
          环境统一管理。占用 GPU 的 Pod 和已分配数量只在该环境可见。
        </p>
        <p v-else class="hint">
          仅受管工作节点允许维护。查看影响和预览都不会改动节点；暂停调度、逐个疏散和恢复调度须分别确认。
          <a href="/help/admin#node-maintenance" target="_blank" rel="noopener">维护步骤与公告要求</a>
        </p>
        <ul class="node-grid" aria-label="节点列表">
          <li v-for="node in data" :key="node.name" class="md-card node-card" :class="{ expanded: maintenanceNode === node.name }" :data-testid="`node-${node.name}`">
            <div class="node-head">
              <h3><code>{{ node.name }}</code></h3>
              <GcpStatusPill :state="node.ready ? 'ready' : 'failed'" :label="node.ready ? '就绪' : '未就绪'" size="sm" />
            </div>
            <dl class="facts">
              <dt>分组</dt>
              <dd><code>{{ node.nodeGroup ?? '未分组' }}</code></dd>
              <dt>出网</dt>
              <dd>
                <span v-if="node.egressDirect" class="badge badge--ok">可直连公网</span>
                <span v-else class="badge">不可直连（只能运行出网策略为 none 的工作负载）</span>
              </dd>
              <dt>Rawfile 剩余</dt>
              <dd>{{ node.rawfile.remainingBytes == null ? '不可用' : formatBytes(node.rawfile.remainingBytes) }}</dd>
            </dl>
            <div class="usage">
              <UsageBar label="CPU" :usage="usageView(node.cpu)" :format="formatCores" />
              <UsageBar label="内存" :usage="usageView(node.memory)" :format="formatBytes" />
            </div>
            <div v-if="node.gpu.length > 0" class="gpu-rows">
              <div v-for="gpu in node.gpu" :key="gpu.resourceName" class="gpu-row" :data-testid="`gpu-${node.name}-${gpu.resourceName}`">
                <div class="gpu-title">
                  <strong>{{ gpu.model }}</strong>
                  <span class="badge">{{ GPU_MODE_LABEL[gpu.mode] }}</span>
                  <span v-if="gpu.config" class="badge mono">{{ gpuConfigLabel(gpu.config) }}</span>
                </div>
                <span class="hint">
                  <code>{{ gpu.resourceName }}</code> · 已分配 {{ gpu.allocated ?? '不可用' }} / 可分配 {{ gpu.allocatable }}
                </span>
                <span v-if="gpu.holders == null" class="hint">占用者：不可用</span>
                <span v-else-if="gpu.holders.length === 0" class="hint">占用者：无</span>
                <ul v-else class="holders" aria-label="GPU 占用者">
                  <li v-for="holder in gpu.holders" :key="`${holder.namespace}/${holder.pod}`"><code>{{ holderLabel(holder) }}</code></li>
                </ul>
              </div>
            </div>
            <template v-if="canManage(node)">
              <div class="actions">
                <button type="button" class="tonal-button small" :disabled="maintaining" @click="openGroup(node)">改分组</button>
                <button v-if="switchableGpus(node).length > 0" type="button" class="tonal-button small" :disabled="maintaining" @click="openGpu(node)">切换 GPU 模式</button>
                <button
                  type="button"
                  class="outlined-button small"
                  :data-testid="`node-maintenance-${node.name}`"
                  :aria-expanded="maintenanceNode === node.name"
                  :aria-controls="maintenanceNode === node.name ? 'node-maintenance-panel' : undefined"
                  :disabled="maintaining || saving"
                  @click="maintenanceNode = maintenanceNode === node.name ? null : node.name"
                >{{ maintenanceNode === node.name ? '收起维护详情' : '查看维护影响' }}</button>
              </div>
              <NodeMaintenancePanel
                v-if="maintenanceNode === node.name"
                :node-name="node.name"
                @busy="maintaining = $event"
                @forbidden="revoke"
              />
            </template>
            <p v-else-if="writable" class="hint">此节点未获维护授权，仅供查看。</p>
          </li>
        </ul>
      </template>
    </AsyncStateView>
    <FormDialog :open="groupTarget !== null" :title="`修改 ${groupTarget?.name ?? ''} 的分组`" :busy="saving" @close="closeDialogs">
      <form id="node-group-form" class="dialog-form" novalidate @submit.prevent="saveGroup">
        <label class="field">
          <span class="field-label">分组名</span>
          <input v-model.trim="groupValue" class="text-input mono" data-testid="node-group-input" />
          <span v-if="groupError" class="field-error" role="alert">{{ groupError }}</span>
        </label>
        <p class="hint">修改后，新建的容器、VM 和任务按新分组调度；已运行的工作负载不受影响。</p>
      </form>
      <DiagnosticBanner v-if="failure" :diagnostic="failure.diagnostic" />
      <template #actions>
        <button type="button" class="text-button" :disabled="saving" @click="closeDialogs">取消</button>
        <button type="submit" form="node-group-form" class="filled-button" :disabled="saving || !writable" data-testid="node-group-save">保存</button>
      </template>
    </FormDialog>
    <FormDialog :open="gpuTarget !== null" :title="`切换 ${gpuTarget?.name ?? ''} 的 GPU 模式`" :busy="saving" @close="closeDialogs">
      <fieldset class="field">
        <legend class="field-label">模式</legend>
        <label class="checkbox">
          <input v-model="gpuMode" type="radio" value="exclusive" name="gpu-mode" data-testid="gpu-mode-exclusive" />
          <span>独占：每个工作负载独占整块 GPU（资源名 <code>nvidia.com/gpu</code>）</span>
        </label>
        <label class="checkbox">
          <input v-model="gpuMode" type="radio" value="time_slice" name="gpu-mode" data-testid="gpu-mode-time-slice" />
          <span>时间片：多个工作负载轮流使用同一块 GPU（资源名 <code>nvidia.com/gpu.shared</code>）</span>
        </label>
      </fieldset>
      <fieldset v-if="gpuMode === 'time_slice'" class="field">
        <legend class="field-label">每块 GPU 的副本数</legend>
        <div class="checks">
          <label v-for="replicas in TIME_SLICE_REPLICAS" :key="replicas" class="checkbox">
            <input v-model="gpuReplicas" type="radio" :value="replicas" name="gpu-replicas" :data-testid="`gpu-replicas-${replicas}`" />
            <span>{{ replicas }}</span>
          </label>
        </div>
      </fieldset>
      <div class="impact" data-testid="gpu-impact">
        <p>切换后可分配资源会在 <code>nvidia.com/gpu</code> 和 <code>nvidia.com/gpu.shared</code> 之间变化，请求旧资源名的规格和任务在该节点上将无法调度。</p>
        <p v-if="gpuMode === 'time_slice'" class="warning-text">时间片没有显存隔离：同一块 GPU 上的工作负载共享全部显存，一个工作负载占满显存会导致其他工作负载分配失败。时间片也不保证算力份额。</p>
      </div>
      <div v-if="dialogHolders === null" class="hint" data-testid="gpu-holders-unknown">占用者：不可用。平台仍会在切换时检查占用。</div>
      <div v-else-if="dialogHolders.length > 0" class="holders-block" role="alert" data-testid="gpu-holders">
        <p>以下 Pod 正在使用该节点的 GPU，删除它们之后才能切换：</p>
        <ul class="holders">
          <li v-for="holder in dialogHolders" :key="`${holder.namespace}/${holder.pod}`"><code>{{ holderLabel(holder) }}</code></li>
        </ul>
      </div>
      <DiagnosticBanner v-if="failure" :diagnostic="failure.diagnostic" />
      <ul v-if="failure?.references.length" class="holders" data-testid="gpu-failure-references">
        <li v-for="reference in failure.references" :key="`${reference.field}:${reference.message}`"><code>{{ referenceLabel(reference) }}</code></li>
      </ul>
      <template #actions>
        <button type="button" class="text-button" :disabled="saving" @click="closeDialogs">取消</button>
        <button type="button" class="filled-button" :disabled="!canSwitch" data-testid="gpu-switch-confirm" @click="saveGpu">切换</button>
      </template>
    </FormDialog>
  </div>
</template>
<script setup lang="ts">
import { computed, defineAsyncComponent, ref, shallowRef } from 'vue'
import { listAdminNodes, updateAdminNode } from '@labweaver/client-sdk'
import type { AdminNode, UpdateNode } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import UsageBar from '@/components/common/UsageBar.vue'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure, referenceLabel, type AdminFailure } from '@/utils/adminDiagnostics'
import { formatBytes } from '@/utils/format'
import {
  GPU_MODE_LABEL,
  TIME_SLICE_REPLICAS,
  gpuConfigLabel,
  gpuConfigValue,
  gpuHolders,
  holderLabel,
  nodeGroupError,
  switchableGpus,
  usageView,
} from '@/utils/nodes'
import { formatCores } from '@/utils/quantity'
const NodeMaintenancePanel = defineAsyncComponent(() => import('./NodeMaintenancePanel.vue'))
const nodes = ref<AsyncState<AdminNode[]>>({ kind: 'idle' })
const groupTarget = shallowRef<AdminNode | null>(null)
const gpuTarget = shallowRef<AdminNode | null>(null)
const groupValue = ref('')
const groupError = ref('')
const gpuMode = ref<'exclusive' | 'time_slice'>('exclusive')
const gpuReplicas = ref<number>(4)
const saving = ref(false)
const failure = shallowRef<AdminFailure | null>(null)
const loaded = computed(() => (nodes.value.kind === 'success' ? nodes.value.data : []))
const writable = ref(false)
const denied = shallowRef<DiagnosticViewModel | null>(null)
const maintenanceNode = ref<string | null>(null)
const maintaining = ref(false)
function canManage(node: AdminNode) {
  return writable.value && node.maintenanceAllowed === true
}
function revoke(diagnostic: DiagnosticViewModel | null = null) {
  denied.value = diagnostic
  writable.value = false
  maintenanceNode.value = null
  maintaining.value = false
}
const adminStage = computed(() => loaded.value.find((node) => node.adminStage)?.adminStage ?? null)
const dialogHolders = computed(() => (gpuTarget.value ? gpuHolders(gpuTarget.value) : null))
const currentConfig = computed(() => (gpuTarget.value ? switchableGpus(gpuTarget.value)[0]?.config ?? null : null))
const chosenConfig = computed(() => gpuConfigValue(gpuMode.value, gpuReplicas.value))
const canSwitch = computed(() => writable.value && !saving.value && dialogHolders.value?.length === 0 && chosenConfig.value !== currentConfig.value)
async function load() {
  if (maintaining.value || nodes.value.kind === 'loading') return
  revoke()
  nodes.value = { kind: 'loading', message: '加载节点…' }
  try {
    const result = await listAdminNodes()
    if (result.error) throw result.error
    writable.value = result.data.nodeAdmin === true
    nodes.value = result.data.items.length > 0 ? { kind: 'success', data: result.data.items } : { kind: 'empty' }
  } catch (error) {
    nodes.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'NODES_LIST_FAILED', '加载节点失败。') }
  }
}
function closeDialogs() {
  if (saving.value) return
  groupTarget.value = null
  gpuTarget.value = null
  failure.value = null
  groupError.value = ''
}
function openGroup(node: AdminNode) {
  closeDialogs()
  groupValue.value = node.nodeGroup ?? ''
  groupTarget.value = node
}
function openGpu(node: AdminNode) {
  closeDialogs()
  const config = switchableGpus(node)[0]?.config ?? 'exclusive'
  const replicas = Number(/^time-slice-(\d+)$/.exec(config)?.[1])
  gpuMode.value = replicas ? 'time_slice' : 'exclusive'
  gpuReplicas.value = replicas || 4
  gpuTarget.value = node
}
function replaceNode(updated: AdminNode) {
  if (nodes.value.kind !== 'success') return
  nodes.value = { kind: 'success', data: nodes.value.data.map((node) => (node.name === updated.name ? updated : node)) }
}
async function patch(node: AdminNode, body: UpdateNode): Promise<boolean> {
  if (maintaining.value || saving.value || !canManage(node)) return false
  saving.value = true
  failure.value = null
  try {
    const result = await updateAdminNode({ path: { nodeName: node.name }, headers: { 'If-Match': node.resourceVersion }, body })
    if (result.error) {
      failure.value = adminFailure(result.error, 'NODE_UPDATE_FAILED', '修改节点失败。')
      if (result.error.status === 403 || result.error.diagnosticCode === 'node_admin_elsewhere') revoke(failure.value.diagnostic)
      return false
    }
    replaceNode(result.data)
    void load()
    return true
  } finally {
    saving.value = false
  }
}
async function saveGroup() {
  const node = groupTarget.value
  if (!node) return
  groupError.value = nodeGroupError(groupValue.value) ?? ''
  if (groupError.value) return
  if (await patch(node, { nodeGroup: groupValue.value })) closeDialogs()
}
async function saveGpu() {
  const node = gpuTarget.value
  if (!node || !canSwitch.value) return
  if (await patch(node, { gpuConfig: chosenConfig.value })) closeDialogs()
}
void load()
</script>
<style scoped>
.nodes-admin-view {
  display: grid;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}
.page-header h1 { font: var(--md-sys-headline-small); }
.page-header p, .hint { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.list-header { display: flex; align-items: center; justify-content: space-between; }
.list-header h2 { font: var(--md-sys-title-medium); }
.readonly-note { padding: var(--space-3) var(--space-4); margin-bottom: var(--space-3); font: var(--md-sys-body-medium); }
.node-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(100%, 340px), 1fr));
  gap: var(--space-4);
  padding: 0;
  list-style: none;
}
.node-card.expanded { grid-column: 1 / -1; }
.node-card {
  display: grid;
  min-inline-size: 0;
  overflow-wrap: anywhere;
  align-content: start;
  gap: var(--space-3);
  padding: var(--space-4);
}
.node-head, .gpu-title, .actions, .checks, .checkbox {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}
.node-head { justify-content: space-between; }
.node-head h3 { font: var(--md-sys-title-small); }
.facts {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: var(--space-1) var(--space-3);
  font: var(--md-sys-body-small);
}
.facts dt { color: var(--md-sys-color-on-surface-variant); }
.usage, .gpu-rows, .dialog-form, .impact { display: grid; gap: var(--space-2); }
.gpu-row {
  display: grid;
  gap: var(--space-1);
  padding: var(--space-2) var(--space-3);
  border-radius: var(--md-sys-shape-small);
  background: var(--md-sys-color-surface-container-low);
}
.badge {
  padding: 0 var(--space-2);
  border-radius: var(--md-sys-shape-full);
  background: var(--md-sys-color-surface-container-highest);
  font: var(--md-sys-label-small);
}
.badge--ok { background: var(--md-sys-color-secondary-container); color: var(--md-sys-color-on-secondary-container); }
.holders {
  display: grid;
  gap: var(--space-1);
  padding-left: var(--space-4);
  font: var(--md-sys-body-small);
}
.holders-block { display: grid; gap: var(--space-1); color: var(--md-sys-color-error); }
.warning-text { color: var(--md-sys-color-error); }
.field { display: grid; gap: var(--space-1); border: none; }
.field-label { font: var(--md-sys-label-medium); }
.field-error { color: var(--md-sys-color-error); font: var(--md-sys-body-small); }
.mono { font-family: var(--md-sys-font-family-mono); }
</style>
