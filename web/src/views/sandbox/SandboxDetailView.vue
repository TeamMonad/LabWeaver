<template>
  <div class="sandbox-detail-view">
    <RouterLink class="back-link" :to="{ path: '/sandboxes', query: { projectId: route.query.projectId } }">
      <SvgIcon name="arrow_back" size="sm" aria-hidden="true" />
      <span>返回会话列表</span>
    </RouterLink>

    <DiagnosticBanner v-if="refreshDiagnostic" :diagnostic="refreshDiagnostic" severity="warning" data-testid="sandbox-refresh-failure" @retry="load" />
    <AsyncStateView :state="sandboxState" @retry="load">
      <template #success="{ data }">
        <header class="page-header">
          <div>
            <h1>Sandbox <code>{{ shortId(data.sandboxId) }}</code></h1>
            <p class="subtitle">规格 {{ data.effectiveProfile.name }} · 第 {{ data.generation }} 代</p>
          </div>
          <div class="header-actions">
            <button type="button" class="text-button small" @click="load">刷新</button>
            <button
              v-if="mutable"
              type="button"
              class="outlined-button small danger-button"
              :disabled="data.status === 'deleting' || data.status === 'deleted' || deleting"
              data-testid="sandbox-delete"
              @click="confirmDelete = true"
            >
              删除会话
            </button>
          </div>
        </header>

        <section class="md-card status-card" aria-label="会话状态">
          <dl class="facts">
            <div>
              <dt>会话状态</dt>
              <dd><GcpStatusPill :state="data.status" :label="SANDBOX_STATUS_LABEL[data.status]" data-testid="sandbox-status" /></dd>
            </div>
            <div>
              <dt>容器观察</dt>
              <dd>
                <GcpStatusPill :state="data.resourceStatus" :label="resourceStatusLabel(data.resourceStatus)" size="sm" data-testid="sandbox-resource-status" />
                <span class="fact-note">{{ data.observedAt ? `观察于 ${formatTimestamp(data.observedAt)}` : '尚无观察记录' }}</span>
              </dd>
            </div>
            <template v-if="data.status === 'ready'">
              <div><dt>CPU</dt><dd data-testid="sandbox-cpu">{{ metrics?.cpu ?? '读取中…' }}</dd></div>
              <div>
                <dt>内存</dt>
                <dd>
                  <span data-testid="sandbox-memory">{{ metrics?.memory ?? '读取中…' }}</span>
                  <span v-if="metrics?.observedAt" class="fact-note" data-testid="sandbox-metrics-read-at">读取于 {{ formatTimestamp(metrics.observedAt) }}，每 30 秒刷新</span>
                  <span v-if="metrics && (metrics.cpu === METRIC_UNAVAILABLE || metrics.memory === METRIC_UNAVAILABLE)" class="fact-note" data-testid="sandbox-metrics-unavailable">监控暂无样本或读取失败，30 秒后自动重试。</span>
                </dd>
              </div>
            </template>
            <div><dt>空闲到期</dt><dd>{{ formatTimestamp(data.idleExpiresAt) }}（空闲 {{ formatSeconds(data.idleTimeoutSeconds) }} 后回收）</dd></div>
            <div><dt>最长到期</dt><dd data-testid="sandbox-max-expires">{{ formatTimestamp(data.maxExpiresAt) }}（不能续期）</dd></div>
            <div><dt>最近活动</dt><dd>{{ formatTimestamp(data.lastActivityAt) }}</dd></div>
            <div><dt>会话标识</dt><dd><code>{{ data.externalSessionId }}</code></dd></div>
            <div v-if="data.previousSandboxId"><dt>上一代</dt><dd><code>{{ data.previousSandboxId }}</code></dd></div>
            <div><dt>资源 ID</dt><dd><code>{{ data.resourceId ?? '尚未分配' }}</code></dd></div>
            <div v-if="Object.keys(data.env).length > 0">
              <dt>环境变量</dt>
              <dd data-testid="sandbox-env-facts"><code v-for="(value, name) in data.env" :key="name" class="env-fact">{{ name }}={{ value }}</code></dd>
            </div>
            <div v-if="data.secretEnvNames.length > 0">
              <dt>密钥变量</dt>
              <dd data-testid="sandbox-secret-names"><code v-for="name in data.secretEnvNames" :key="name" class="env-fact">{{ name }}</code><span class="fact-note">（值只写，不会显示）</span></dd>
            </div>
          </dl>
          <p v-if="data.workspaceReset" class="status-note">这是同一会话标识的新一代会话，/workspace 是全新的空目录；上一代的文件不会恢复，已发布的产物仍可下载。</p>
          <p v-if="data.resourceStatus === 'unknown'" class="status-note">平台暂时无法观察容器的实际状态。这不代表会话失败；页面显示的是最近一次观察结果。</p>
          <p v-if="data.status === 'creating'" class="status-note">容器创建中。现在提交的命令会排队，容器就绪后按顺序运行。</p>
          <div v-if="data.status === 'failed'" class="status-note status-note--error" role="alert">
            <p>会话创建失败。请删除该会话以清理已创建的部分资源，再新建会话。</p>
            <pre v-if="data.failure" class="failure">{{ JSON.stringify(data.failure, null, 2) }}</pre>
          </div>
          <div v-if="mutable && (data.status === 'ready' || data.status === 'creating')" class="renew">
            <label class="field">
              <span class="field-label">空闲回收时间（秒，最多 {{ data.effectiveProfile.idleMaxSeconds }}）</span>
              <input v-model.trim="renewIdle" class="text-input" inputmode="numeric" :placeholder="String(data.idleTimeoutSeconds)" data-testid="sandbox-renew-idle" />
            </label>
            <button type="button" class="tonal-button small" :disabled="renewing" data-testid="sandbox-renew" @click="renew(data)">续期</button>
            <span class="fact-note">续期只重置空闲计时，不会延长最长到期时间。</span>
          </div>
          <p v-if="renewError" class="form-error" role="alert">{{ renewError }}</p>
          <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" />
          <OperationStatus v-if="deletion.state.kind !== 'idle'" :state="deletion.state" label="删除" @retry="deletion.retry()" />
        </section>

        <template v-if="data.status === 'ready' || data.status === 'creating'">
          <section class="md-card section-card">
            <SandboxExecutionsPanel
              :sandbox-id="data.sandboxId"
              :actor-id="actorId ?? ''"
              :writable="operable"
              :max-timeout-seconds="data.effectiveProfile.maxTimeoutSeconds"
              @activity="load"
            />
          </section>
        </template>
        <template v-if="data.status === 'ready'">
          <section class="md-card section-card">
            <SandboxFilesPanel :sandbox-id="data.sandboxId" :writable="operable" :can-publish="mutable" @publish="(path) => artifactsPanel?.addPath(path)" @activity="load" />
          </section>
          <section class="md-card section-card">
            <SandboxTerminalPanel :sandbox-id="data.sandboxId" :actor-id="actorId ?? ''" :can-open="operable" />
          </section>
        </template>
        <section v-if="data.status !== 'creating'" class="md-card section-card">
          <SandboxArtifactsPanel ref="artifactsPanel" :sandbox-id="data.sandboxId" :can-publish="mutable && data.status === 'ready'" :can-delete="mutable" @activity="load" />
        </section>

        <ConfirmDialog
          :open="confirmDelete"
          title="删除会话？"
          description="删除会取消排队和运行中的命令、关闭终端，并回收容器和它的磁盘（/workspace 中的文件不再可读）。已发布的产物在保留期内仍可下载。"
          confirm-text="删除"
          severity="error"
          @confirm="remove(data)"
          @cancel="confirmDelete = false"
        />
      </template>
    </AsyncStateView>
  </div>
</template>

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { RouterLink, useRoute } from 'vue-router'
import { deleteSandbox, getSandbox, renewSandbox } from '@labweaver/client-sdk'
import type { Sandbox } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import OperationStatus from '@/components/common/OperationStatus.vue'
import SvgIcon from '@/components/common/SvgIcon.vue'
import SandboxArtifactsPanel from '@/components/sandbox/SandboxArtifactsPanel.vue'
import SandboxExecutionsPanel from '@/components/sandbox/SandboxExecutionsPanel.vue'
import SandboxFilesPanel from '@/components/sandbox/SandboxFilesPanel.vue'
import SandboxTerminalPanel from '@/components/sandbox/SandboxTerminalPanel.vue'
import { useAuth } from '@/composables/useAuth'
import { useProjects } from '@/composables/useProjects'
import { useOperationFollower } from '@/composables/useOperationFollower'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { formatTimestamp, idempotencyKey, shortId } from '@/utils/format'
import { actorIdFromProfile } from '@/utils/navigation'
import { canMutate, canOperate } from '@/utils/projectAccess'
import { METRIC_UNAVAILABLE, SANDBOX_STATUS_LABEL, formatSeconds, readSandboxMetrics, resourceStatusLabel, type MetricsView } from '@/utils/sandbox'

const METRICS_REFRESH_MS = 30_000

const route = useRoute()
const auth = useAuth()
const actorId = computed(() => actorIdFromProfile(auth.user.value?.profile))
const projects = useProjects()
/**
 * Role in the project the shell resolved from `?projectId=`. Commands, files
 * and the terminal are Operate (organization administrators too); deleting,
 * renewing and publishing or deleting artifacts are Mutate. Viewers only read.
 */
const role = computed(() => projects.selectedProject?.effectiveRole ?? null)
const operable = computed(() => Boolean(actorId.value) && canOperate(role.value))
const mutable = computed(() => Boolean(actorId.value) && canMutate(role.value))
const sandboxId = computed(() => String(route.params.sandboxId ?? ''))

const sandboxState = ref<AsyncState<Sandbox>>({ kind: 'idle' })
const renewIdle = ref('')
const renewError = ref('')
const renewing = ref(false)
const deleting = ref(false)
const confirmDelete = ref(false)
const actionDiagnostic = ref<DiagnosticViewModel | null>(null)
/** A background refresh that failed while the page already shows the session: the panels (and an open terminal) stay. */
const refreshDiagnostic = ref<DiagnosticViewModel | null>(null)
const artifactsPanel = ref<InstanceType<typeof SandboxArtifactsPanel> | null>(null)
const deletion = useOperationFollower(() => { void load() })

const sandbox = computed(() => (sandboxState.value.kind === 'success' ? sandboxState.value.data : null))
const transitional = computed(() => sandbox.value?.status === 'creating' || sandbox.value?.status === 'deleting')
/** CPU and memory of a running session's container, read again every 30 s while the tab is visible. */
const metrics = ref<MetricsView | null>(null)
const metricsResource = computed(() => (sandbox.value?.status === 'ready' ? sandbox.value.resourceId ?? null : null))
const metricsActive = computed(() => metricsResource.value !== null)

let generation = 0
async function load() {
  const current = ++generation
  const id = sandboxId.value
  if (sandboxState.value.kind !== 'success') sandboxState.value = { kind: 'loading', message: '加载会话…' }
  const result = await getSandbox({ path: { id } })
  if (current !== generation) return
  if (result.error) {
    const diagnostic = diagnosticFromError(result.error, 'SANDBOX_READ_FAILED', '读取会话失败。')
    if (sandboxState.value.kind === 'success') refreshDiagnostic.value = { ...diagnostic, message: `刷新会话状态失败，页面显示的是上一次读取的结果。${diagnostic.message}` }
    else sandboxState.value = { kind: 'error', diagnostic }
    return
  }
  refreshDiagnostic.value = null
  sandboxState.value = { kind: 'success', data: result.data }
}

let metricsGeneration = 0
async function loadMetrics() {
  const current = sandbox.value
  if (!current || metricsResource.value === null) return
  const run = ++metricsGeneration
  const view = await readSandboxMetrics(current)
  if (run === metricsGeneration && metricsResource.value === current.resourceId) metrics.value = view
}

async function renew(data: Sandbox) {
  renewError.value = ''
  actionDiagnostic.value = null
  let idleTimeoutSeconds: number | undefined
  if (renewIdle.value) {
    const seconds = Number(renewIdle.value)
    if (!Number.isInteger(seconds) || seconds <= 0 || seconds > data.effectiveProfile.idleMaxSeconds) {
      renewError.value = `空闲回收时间必须是 1 到 ${data.effectiveProfile.idleMaxSeconds} 之间的整数秒。`
      return
    }
    idleTimeoutSeconds = seconds
  }
  renewing.value = true
  try {
    const result = await renewSandbox({
      path: { id: data.sandboxId },
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: idleTimeoutSeconds === undefined ? {} : { idleTimeoutSeconds },
    })
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'SANDBOX_RENEW_FAILED', '续期失败。')
      return
    }
    renewIdle.value = ''
    sandboxState.value = { kind: 'success', data: result.data }
  } finally {
    renewing.value = false
  }
}

async function remove(data: Sandbox) {
  confirmDelete.value = false
  if (deleting.value) return
  deleting.value = true
  actionDiagnostic.value = null
  try {
    const result = await deleteSandbox({ path: { id: data.sandboxId }, headers: { 'Idempotency-Key': idempotencyKey() } })
    if (result.error) {
      actionDiagnostic.value = diagnosticFromError(result.error, 'SANDBOX_DELETE_FAILED', '删除会话失败。')
      return
    }
    deletion.follow(result.data.statusUrl)
    await load()
  } finally {
    deleting.value = false
  }
}

useVisiblePolling(load, transitional, 3_000, 15_000)
useVisiblePolling(loadMetrics, metricsActive, METRICS_REFRESH_MS, METRICS_REFRESH_MS)
watch(metricsResource, (id) => {
  metricsGeneration++
  metrics.value = null
  if (id) void loadMetrics()
})
void load()
</script>

<style scoped>
.sandbox-detail-view {
  display: grid;
  gap: var(--space-5);
  max-width: var(--content-max-width);
  margin: 0 auto;
}

.back-link {
  display: inline-flex;
  align-items: center;
  gap: var(--space-1);
  font: var(--md-sys-label-large);
}

.page-header {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-start;
  justify-content: space-between;
  gap: var(--space-3);
  margin-bottom: var(--space-4);
}

.page-header h1 {
  font: var(--md-sys-headline-small);
}

.subtitle,
.fact-note,
.status-note {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}

.header-actions,
.renew {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-end;
  gap: var(--space-2);
}

.status-card,
.section-card {
  display: grid;
  gap: var(--space-3);
  padding: var(--space-5);
  margin-bottom: var(--space-4);
}

.facts {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(240px, 1fr));
  gap: var(--space-3) var(--space-4);
}

.facts dt {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-label-medium);
}

.facts dd {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
  font: var(--md-sys-body-medium);
  word-break: break-all;
}

.status-note--error {
  color: var(--md-sys-color-error);
}

.failure {
  max-height: 200px;
  overflow: auto;
  font-size: 12px;
  white-space: pre-wrap;
}

.field {
  display: grid;
  gap: var(--space-1);
}

.field-label {
  font: var(--md-sys-label-medium);
}

.renew .text-input {
  width: 160px;
}

.form-error {
  color: var(--md-sys-color-error);
}

.env-fact {
  display: inline-block;
  margin: 0 var(--space-2) var(--space-1) 0;
  word-break: break-all;
}
</style>
