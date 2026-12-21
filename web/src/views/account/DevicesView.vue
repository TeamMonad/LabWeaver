<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>实验网络</h1>
      <p>实验网络把项目里的机器和你的电脑接进同一个虚拟网络，离开校园网也能访问实验机器。「我的设备」只列出属于你自己的设备；删除只是把设备移出实验网络，不会删除机器本身。</p>
    </header>

    <section class="md-card lw-card list-header-card" aria-labelledby="device-list-title">
      <div class="list-header">
        <h2 id="device-list-title">我的设备</h2>
        <button type="button" class="text-button small" :disabled="devices.kind === 'loading'" data-testid="device-refresh" @click="load()">刷新</button>
      </div>
      <AsyncStateView :state="devices" empty-text="你还没有接入实验网络的设备。" @retry="load()">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="data" aria-label="设备列表">
            <template #hostname="{ row }"><code>{{ row.hostname }}</code></template>
            <template #ip="{ row }"><code>{{ row.ip }}</code></template>
            <template #firstSeen="{ row }">{{ formatTimestamp(row.firstSeen) }}</template>
            <template #lastSeen="{ row }">{{ formatTimestamp(row.lastSeen) }}</template>
            <template #actions="{ row }">
              <button type="button" class="text-button small danger-text" :data-testid="`device-delete-${row.id}`" @click="remove(row)">删除</button>
            </template>
          </DataTable>
        </template>
      </AsyncStateView>
      <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" />
    </section>

    <DeviceFlowsPanel v-if="reader?.platformAdmin" />

    <section class="md-card lw-card client-card" aria-labelledby="client-title">
      <h2 id="client-title">安装客户端并登录</h2>
      <p>开发（dev）、测试（test）和生产（prod）的实验网络相互独立。请使用当前门户的登录地址，不要套用其他环境的命令。</p>
      <p class="tailscale-warning" role="note" data-testid="tailscale-overwrite-warning">
        <strong>注意：</strong>如果本机已登录个人或公司的 Tailscale 账号，直接运行 <code>tailscale up --login-server ...</code> 会切换并断开原有网络。建议先确认是否只需 SSH/VS Code 连接虚拟机（此时优先使用 <RouterLink to="/downloads">lw vm ssh</RouterLink>，无需 VPN），或使用 <code>tailscale login --login-server ...</code> 添加独立配置并通过 <code>tailscale switch</code> 切换。
      </p>
      <template v-if="loginServer">
        <p class="command">本站登录地址：<code>{{ loginServer }}</code><CopyButton :text="loginServer" label="复制登录地址" aria-label="复制登录地址" /></p>
        <p>安装对应系统的 Tailscale 客户端，按以下说明连接 Headscale。用当前平台账号完成浏览器授权后，刷新「我的设备」确认接入。</p>
        <ol class="client-steps">
          <li>
            <strong>Windows</strong>：从 Tailscale 官网安装客户端，在开始菜单打开 Tailscale 命令行（PowerShell）执行：
            <p class="command"><code>tailscale up --login-server {{ loginServer }}</code><CopyButton :text="`tailscale up --login-server ${loginServer}`" label="复制 Windows 登录命令" aria-label="复制 Windows 登录命令" /></p>
          </li>
          <li>
            <strong>macOS</strong>：从 App Store 安装 Tailscale，然后在终端执行：
            <p class="command"><code>/Applications/Tailscale.app/Contents/MacOS/Tailscale up --login-server {{ loginServer }}</code><CopyButton :text="`/Applications/Tailscale.app/Contents/MacOS/Tailscale up --login-server ${loginServer}`" label="复制 macOS 登录命令" aria-label="复制 macOS 登录命令" /></p>
          </li>
          <li>
            <strong>Linux</strong>：按发行版安装 Tailscale 客户端后执行：
            <p class="command"><code>tailscale up --login-server {{ loginServer }}</code><CopyButton :text="`tailscale up --login-server ${loginServer}`" label="复制 Linux 登录命令" aria-label="复制 Linux 登录命令" /></p>
          </li>
          <li>
            <strong>手机（iOS / Android）</strong>：安装 Tailscale 应用，在添加账户或更改控制服务器时填入 <code>{{ loginServer }}</code>。
          </li>
        </ol>
      </template>
      <p v-else class="hint" data-testid="client-login-server-unknown">本站未提供有效的实验网络登录地址。请联系平台管理员确认本站是否开通实验网络，并获取正确的 <code>--login-server</code> 地址。</p>
    </section>

    <ConfirmDialog
      :open="!!removing"
      title="删除设备？"
      :description="removing ? `设备「${removing.hostname}」（${removing.ip}）将被移出实验网络，需要重新登录客户端才能再次接入。` : ''"
      confirm-text="删除"
      severity="error"
      @confirm="runRemove"
      @cancel="removing = null"
    />
  </div>
</template>
<script setup lang="ts">
import { computed, ref } from 'vue'
import { deleteMyDevice, listMyDevices } from '@labweaver/client-sdk'
import type { TailnetDevice } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import CopyButton from '@/components/common/CopyButton.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import DeviceFlowsPanel from '@/components/supervisor/DeviceFlowsPanel.vue'
import { useNavigation } from '@/composables/useNavigation'
import { diagnosticFromError, extractProblemDetails, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { formatTimestamp, idempotencyKey } from '@/utils/format'
const { reader, runtimeConfig } = useNavigation()
const devices = ref<AsyncState<TailnetDevice[]>>({ kind: 'idle' })
const removing = ref<TailnetDevice | null>(null)
const actionDiagnostic = ref<DiagnosticViewModel | null>(null)
const loginServer = computed(() => runtimeConfig.value.kind === 'ready' ? runtimeConfig.value.vpnLoginServer : null)
const columns: DataTableColumn[] = [
  { key: 'hostname', title: '主机名' },
  { key: 'ip', title: 'IP' },
  { key: 'firstSeen', title: '首次接入' },
  { key: 'lastSeen', title: '最近在线' },
  { key: 'actions', title: '操作' },
]
async function load() {
  devices.value = { kind: 'loading', message: '加载设备…' }
  try {
    const result = await listMyDevices()
    if (result.error) {
      const status = extractProblemDetails(result.error)?.status
      const diagnostic = diagnosticFromError(result.error, 'DEVICE_LIST_FAILED', '加载实验网络设备失败。')
      // 401/403 means this deployment or account has no access network, which is
      // different from a broken list: say so instead of offering a retry loop.
      devices.value = status === 401 || status === 403
        ? { kind: 'blocked', diagnostic: makeDiagnostic(diagnostic.code, '当前账号或站点没有开通实验网络，请联系平台管理员。', false, extractProblemDetails(result.error)) }
        : { kind: 'error', diagnostic }
      return
    }
    devices.value = result.data.items.length > 0 ? { kind: 'success', data: result.data.items } : { kind: 'empty' }
  } catch (error) {
    devices.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'DEVICE_LIST_FAILED', '加载实验网络设备失败。') }
  }
}
function remove(device: TailnetDevice) {
  actionDiagnostic.value = null
  removing.value = device
}
async function runRemove() {
  const device = removing.value
  removing.value = null
  if (!device) return
  actionDiagnostic.value = null
  const result = await deleteMyDevice({ path: { deviceId: device.id }, headers: { 'Idempotency-Key': idempotencyKey() } })
  if (result.error) {
    actionDiagnostic.value = diagnosticFromError(result.error, 'DEVICE_DELETE_FAILED', `删除设备「${device.hostname}」失败。`)
    return
  }
  void load()
}
void load()
</script>
<style scoped>
.lw-page { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--space-5); }
.list-header-card { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--space-3); padding: var(--space-5); }
.list-header { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-2); }
.client-card { display: grid; gap: var(--space-3); padding: var(--space-5); }
.client-card h2 { font: var(--md-sys-title-medium); }
.client-steps { display: grid; gap: var(--space-3); padding-inline-start: var(--space-5); font: var(--md-sys-body-medium); }
.command { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); margin-block: var(--space-1); }
.client-card, .client-steps, .client-steps li { min-inline-size: 0; overflow-wrap: anywhere; }
.command code { padding: var(--space-1) var(--space-2); border-radius: var(--md-sys-shape-small); background: var(--md-sys-color-surface-container-low); font-family: var(--md-sys-font-family-mono); }
.tailscale-warning {
  padding: var(--space-3);
  border-inline-start: 3px solid var(--md-sys-color-tertiary);
  border-radius: var(--md-sys-shape-small);
  background: var(--md-sys-color-surface-container-low);
  font: var(--md-sys-body-small);
}
.danger-text { color: var(--md-sys-color-error); }
</style>