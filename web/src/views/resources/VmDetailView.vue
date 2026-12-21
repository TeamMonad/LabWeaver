<template>
  <div class="vm-detail-view">
    <RouterLink class="back" :to="{ path: '/resources/vms', query: { projectId: projects.selectedProjectId } }">← 返回 VM 列表</RouterLink>
    <AsyncStateView :state="vm" @retry="load">
      <template #success="{ data }">
        <header class="detail-header">
          <div>
            <h1>VM <code>{{ shortId(data.resourceId) }}</code></h1>
            <p class="subtitle"><GcpStatusPill :state="data.status" :label="vmStateLabel(data)" size="sm" data-testid="vm-state" /></p>
          </div>
          <div v-if="operable" class="actions">
            <button v-if="mutable" type="button" class="tonal-button small" :disabled="busy || data.status !== 'stopped'" data-testid="vm-start" @click="act('start')">启动</button>
            <button type="button" class="tonal-button small" :disabled="busy || data.status !== 'ready'" data-testid="vm-stop" @click="act('stop')">停止</button>
            <ResourceExport
              v-if="mutable && projects.selectedProject?.id === projects.selectedProjectId && data.kind === 'vm' && data.resourceId === resourceId"
              :key="data.resourceId"
              :project-id="projects.selectedProject.id"
              :resource="data"
              :disabled="busy || !!operation"
              @refresh="load"
            />
            <button v-if="mutable" type="button" class="outlined-button small danger-button" :disabled="busy || data.status === 'deleting' || data.status === 'deleted'" data-testid="vm-delete" @click="confirmDelete = true">删除</button>
          </div>
        </header>
        <OperationTracker v-if="operation" :status-url="operation.statusUrl" :label="operation.label" @done="onDone" />
        <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" />
        <div class="tabs" role="tablist" aria-label="VM">
          <button v-for="item in TABS" :key="item.id" type="button" role="tab" class="tab" :class="{ active: tab === item.id }" :aria-selected="tab === item.id" :data-testid="`vm-tab-${item.id}`" @click="tab = item.id">{{ item.label }}</button>
        </div>
        <section v-show="tab === 'overview'" class="md-card section-card" aria-label="概况">
          <dl class="facts">
            <div><dt>资源 ID</dt><dd><code>{{ data.resourceId }}</code></dd></div>
            <div><dt>规格</dt><dd>{{ spec ? `${spec.cpu} vCPU · ${spec.memory} · 系统盘 ${spec.systemDiskGiB} GiB` : '—' }}</dd></div>
            <div><dt>GPU</dt><dd>{{ vmGpuLabel(data) }}</dd></div>
            <div><dt>节点分组</dt><dd>{{ spec?.nodeGroup ?? '不限' }}</dd></div>
            <div><dt>出网策略</dt><dd><code>{{ spec?.egressPolicy ?? '—' }}</code></dd></div>
            <div><dt>节点</dt><dd>{{ data.observation?.nodeName ?? '—' }}</dd></div>
            <div><dt>IP</dt><dd><code>{{ data.observation?.ipAddresses?.join(', ') || '—' }}</code></dd></div>
            <div v-if="data.observation?.message && !vmWaitingForQuota(data)"><dt>观察</dt><dd>{{ data.observation.message }}</dd></div>
            <div v-if="vmWaitingForQuota(data)"><dt>等待配额</dt><dd><VmQuotaReason :message="data.observation?.message" :role="role" /></dd></div>
            <div v-if="vmWaitingForNodes(data)"><dt>等待资源</dt><dd>{{ vmCapacitySummary(data.observation?.message) }}</dd></div>
            <div v-if="data.diagnosticCode"><dt>诊断码</dt><dd><code>{{ data.diagnosticCode }}</code></dd></div>
          </dl>
          <div class="ssh-hint" data-testid="vm-ssh-hint">
            <h2>SSH 登录</h2>
            <VmSshAccess v-if="access" :access="access" />
            <div v-if="access?.mode === 'guest-agent'" class="actions">
              <p role="status" class="hint">
                <template v-if="data.status !== 'ready'">请在 VM 运行后核实代理与公钥同步状态。</template>
                <template v-else-if="agentConnected && keysSynchronized">上次观测：代理已连接，VM 报告凭据已同步。这不能确认某把公钥已失效，仍需验证。</template>
                <template v-else>上次观测：{{ agentConnected ? '代理已连接，尚未确认凭据同步' : '尚未确认代理连接' }}。请稍后刷新，持续异常请联系管理员。</template>
                <span v-if="data.lastObservedAt">（{{ formatTimestamp(data.lastObservedAt) }}）</span>
              </p>
              <button type="button" class="text-button small" @click="load">刷新同步状态</button>
            </div>
            <p>在<RouterLink to="/account/ssh-keys">个人设置 → SSH 公钥</RouterLink>核对已登记的公钥，私钥只留在本机。安装 <RouterLink to="/downloads">lw 命令行工具</RouterLink>并登录后，经平台隧道连接 VM 的 22 端口，不需要公网 IP。</p>
            <p v-if="command && !access?.user" class="hint">将下面的「登录用户名」替换为已确认的系统用户名再执行。</p>
            <p v-if="command" class="command">
              <code>{{ command }}</code>
              <CopyButton v-if="access?.user" :text="command" label="复制命令" aria-label="复制 SSH 登录命令" />
            </p>
            <details v-if="sshConfigCommand" class="vscode-guide" data-testid="vm-vscode-guide">
              <summary>使用 VS Code Remote-SSH / ~/.ssh/config 连接</summary>
              <p class="hint">安装 <code>lw</code> CLI（支持 Windows / macOS / Linux）并配置好 <code>LABWEAVER_BASE_URL</code> 与 <code>LABWEAVER_TOKEN</code> 后，运行以下命令生成可直接粘贴到 <code>~/.ssh/config</code> 的配置：</p>
              <p class="vscode-command">
                <code>{{ sshConfigCommand }}</code>
                <CopyButton v-if="access?.user" :text="sshConfigCommand" label="复制命令" aria-label="复制生成 SSH 配置命令" />
              </p>
              <p class="hint">保存后在 VS Code 的 Remote-SSH 中选择主机 <code>lw-{{ data.resourceId }}</code> 即可直连开发，无需公网 IP 或 VPN。</p>
            </details>
            <p class="hint"><code>--</code> 之后的参数原样交给 ssh，例如 <code>-L 8080:localhost:80 -N</code> 转发端口。能建立隧道不代表拥有机内公钥；viewer 不能建立隧道。</p>
          </div>
        </section>
        <section v-if="mountedTabs.vnc" v-show="tab === 'vnc'" class="md-card section-card">
          <VmConsolePanel
            :resource-id="data.resourceId"
            kind="vnc"
            :can-open="operable && data.status === 'ready'"
            :disabled-reason="!operable ? 'viewer 不能打开控制台。' : 'VM 运行后才能打开控制台。'"
          />
        </section>
        <section v-if="mountedTabs.serial" v-show="tab === 'serial'" class="md-card section-card">
          <VmConsolePanel
            :resource-id="data.resourceId"
            kind="serial"
            :can-open="operable && data.status === 'ready'"
            :disabled-reason="!operable ? 'viewer 不能打开控制台。' : 'VM 运行后才能打开控制台。'"
          />
        </section>
      </template>
    </AsyncStateView>
    <ConfirmDialog
      :open="confirmDelete"
      title="删除 VM？"
      description="删除后 VM 和系统盘一并删除，数据不可恢复。挂载的数据卷不会被删除。"
      confirm-text="删除"
      severity="error"
      @confirm="runDelete"
      @cancel="confirmDelete = false"
    />
  </div>
</template>
<script setup lang="ts">
import { computed, reactive, ref, watch } from 'vue'
import { RouterLink, useRoute } from 'vue-router'
import { deleteResource, getResource, startResource, stopResource } from '@labweaver/client-sdk'
import type { Resource } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import CopyButton from '@/components/common/CopyButton.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import OperationTracker from '@/components/common/OperationTracker.vue'
import ResourceExport from '@/components/resources/ResourceExport.vue'
import VmConsolePanel from '@/components/resources/VmConsolePanel.vue'
import VmQuotaReason from '@/components/resources/VmQuotaReason.vue'
import VmSshAccess from '@/components/resources/VmSshAccess.vue'
import { useProjects } from '@/composables/useProjects'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { canMutate, canOperate } from '@/utils/projectAccess'
import type { StatusSnapshot } from '@/utils/statusUrl'
import { sshHint, vmCapacitySummary, vmGpuLabel, vmSpecOf, vmSshAccess, vmStateLabel, vmWaitingForNodes, vmWaitingForQuota } from '@/utils/vms'
type Tab = 'overview' | 'vnc' | 'serial'
const TABS: { id: Tab; label: string }[] = [
  { id: 'overview', label: '概况与 SSH' },
  { id: 'vnc', label: 'VNC' },
  { id: 'serial', label: '串口' },
]
const route = useRoute()
const projects = useProjects()
const role = computed(() => projects.selectedProject?.effectiveRole ?? null)
const operable = computed(() => canOperate(role.value))
const mutable = computed(() => canMutate(role.value))
const resourceId = computed(() => String(route.params.resourceId ?? ''))
const initialTab = String(route.query.tab ?? '')
const tab = ref<Tab>(initialTab === 'vnc' || initialTab === 'serial' ? initialTab : 'overview')
const mountedTabs = reactive({ vnc: tab.value === 'vnc', serial: tab.value === 'serial' })
watch(tab, (next) => {
  if (next === 'vnc') mountedTabs.vnc = true
  else if (next === 'serial') mountedTabs.serial = true
})
const vm = ref<AsyncState<Resource>>({ kind: 'idle' })
const busy = ref(false)
const confirmDelete = ref(false)
const actionDiagnostic = ref<DiagnosticViewModel | null>(null)
const operation = ref<{ statusUrl: string; label: string } | null>(null)
const spec = computed(() => (vm.value.kind === 'success' ? vmSpecOf(vm.value.data) : null))
const access = computed(() => vm.value.kind === 'success' ? vmSshAccess(vm.value.data) : null)
const command = computed(() => vm.value.kind === 'success' && access.value ? sshHint(vm.value.data.resourceId, access.value.user) : null)
const sshConfigCommand = computed(() => {
  if (vm.value.kind !== 'success') return null
  const user = access.value?.user
  return `lw ssh-config ${vm.value.data.resourceId}${user ? ` --user ${user}` : ''}`
})
const agentConnected = computed(() => vm.value.kind === 'success' && vm.value.data.conditions.some((item) => item.type === 'AgentConnected' && item.status === 'True'))
const keysSynchronized = computed(() => vm.value.kind === 'success' && vm.value.data.conditions.some((item) => item.type === 'AccessCredentialsSynchronized' && item.status === 'True'))
const transitional = computed(() => vm.value.kind === 'success' && ['creating', 'deleting'].includes(vm.value.data.status))
useVisiblePolling(() => load(), transitional, 5_000, 15_000)
async function load() {
  const id = resourceId.value
  if (vm.value.kind !== 'success') vm.value = { kind: 'loading', message: '加载 VM…' }
  const result = await getResource({ path: { id } })
  if (id !== resourceId.value) return
  if (result.error) {
    vm.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'VM_READ_FAILED', '读取 VM 失败。') }
    return
  }
  vm.value = { kind: 'success', data: result.data }
}
async function act(action: 'start' | 'stop') {
  busy.value = true
  actionDiagnostic.value = null
  try {
    const send = action === 'start' ? startResource : stopResource
    const result = await send({ path: { id: resourceId.value }, headers: { 'Idempotency-Key': idempotencyKey() } })
    if (result.error) {
      actionDiagnostic.value = adminFailure(result.error, 'VM_ACTION_FAILED', action === 'start' ? '启动 VM 失败。' : '停止 VM 失败。').diagnostic
      return
    }
    operation.value = { statusUrl: result.data.statusUrl, label: action === 'start' ? '启动' : '停止' }
  } finally {
    busy.value = false
  }
}
async function runDelete() {
  confirmDelete.value = false
  busy.value = true
  actionDiagnostic.value = null
  try {
    const result = await deleteResource({ path: { id: resourceId.value }, headers: { 'Idempotency-Key': idempotencyKey() } })
    if (result.error) {
      actionDiagnostic.value = adminFailure(result.error, 'VM_DELETE_FAILED', '删除 VM 失败。').diagnostic
      return
    }
    operation.value = { statusUrl: result.data.statusUrl, label: '删除' }
  } finally {
    busy.value = false
  }
}
function onDone(snapshot: StatusSnapshot) {
  const label = operation.value?.label ?? '操作'
  operation.value = null
  if (!snapshot.succeeded) actionDiagnostic.value = diagnosticFromError(snapshot.result, 'VM_OPERATION_FAILED', `${label}未完成。`, false)
  void load()
}
watch(resourceId, () => {
  vm.value = { kind: 'idle' }
  operation.value = null
  void load()
}, { immediate: true })
</script>
<style scoped>
.vm-detail-view {
  display: grid;
  gap: var(--space-4);
  max-width: var(--content-max-width);
  margin: 0 auto;
}
.detail-header {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-start;
  justify-content: space-between;
  gap: var(--space-3);
}
.detail-header h1 { font: var(--md-sys-headline-small); }
.actions { display: flex; align-items: center; flex-wrap: wrap; gap: var(--space-2); }
.tabs { display: flex; gap: var(--space-1); border-bottom: 1px solid var(--md-sys-color-outline-variant); }
.tab {
  padding: var(--space-2) var(--space-4);
  border: none;
  border-bottom: 2px solid transparent;
  background: none;
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-title-small);
  cursor: pointer;
}
.tab.active { border-bottom-color: var(--md-sys-color-primary); color: var(--md-sys-color-primary); }
.section-card { display: grid; gap: var(--space-4); padding: var(--space-4); }
.facts {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(240px, 1fr));
  gap: var(--space-3);
  font: var(--md-sys-body-medium);
}
.facts dt { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-label-medium); }
.ssh-hint { display: grid; gap: var(--space-2); overflow-wrap: anywhere; }
.vscode-guide {
  display: grid;
  gap: var(--space-2);
  padding: var(--space-3);
  border: 1px solid var(--md-sys-color-outline-variant);
  border-radius: var(--md-sys-shape-small);
  background: var(--md-sys-color-surface-container-low);
}
.vscode-guide summary { cursor: pointer; font: var(--md-sys-title-small); color: var(--md-sys-color-primary); }
.vscode-command { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
.ssh-hint h2 { font: var(--md-sys-title-small); }
.command {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}
.command code {
  padding: var(--space-1) var(--space-2);
  border-radius: var(--md-sys-shape-small);
  background: var(--md-sys-color-surface-container-low);
}
.hint, .subtitle { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
</style>
