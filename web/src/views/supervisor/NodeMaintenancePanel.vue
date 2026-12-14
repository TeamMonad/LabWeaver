<template>
  <section id="node-maintenance-panel" class="maintenance" aria-labelledby="maintenance-title">
    <div class="row">
      <h4 id="maintenance-title">维护影响 · {{ nodeName }}</h4>
      <button type="button" class="text-button small" :disabled="!!busy" data-testid="impact-refresh" @click="readImpact">重新获取影响</button>
      <button v-if="receiptId" type="button" class="text-button small" :disabled="!!busy" data-testid="receipt-refresh" @click="readReceipt">查询最新回执</button>
      <button type="button" class="text-button small" :disabled="!!busy" data-testid="node-diagnostics" @click="readDiagnostics">{{ diagnostics ? '刷新诊断' : '查看节点诊断' }}</button>
    </div>
    <p class="hint">获取影响和查询回执均为只读。重新获取影响后须重新预览，不会取消原操作。收起详情也不会执行或取消操作。</p>
    <p role="status" class="row" data-testid="maintenance-status">
      <template v-if="busy"><span class="spinner" aria-hidden="true" />{{ busy }}</template>
      <template v-else-if="receipt">
        <strong>{{ actions[receipt.operation].label }}</strong>
        <GcpStatusPill :state="receipt.status" :label="statusLabel[receipt.status] ?? receipt.status" size="sm" />
        <span>版本 {{ receipt.version }}</span>
        <span v-if="receipt.accepted && receipt.status !== 'succeeded' && receipt.status !== 'cancelled'">请求已受理，不代表维护成功。</span>
      </template>
      <span v-else-if="impact">当前影响快照，尚未预览具体操作。</span>
    </p>
    <DiagnosticBanner v-if="failure" :diagnostic="failure" :retryable="false" />
    <p v-if="receipt?.detail" class="hint">服务端说明：{{ receipt.detail }}</p>
    <p v-if="receiptId" class="hint">上次操作回执：<code>{{ receiptId }}</code></p>
    <p v-if="uncertain" class="warning" role="alert">操作状态待核实。请先查询最新回执，不要重复执行。</p>
    <template v-if="impact">
      <div class="row">
        <strong>{{ impact.cordoned ? '已暂停调度' : '未暂停调度' }}</strong>
        <span class="hint">节点 UID：<code>{{ impact.nodeUid }}</code></span>
      </div>
      <div class="impact-grid">
        <section>
          <h5>虚拟机（{{ impact.vms.length }}）</h5>
          <ul v-if="impact.vms.length">
            <li v-for="vm in impact.vms" :key="vm.id">{{ vm.name }} · {{ vm.namespace }} · 项目 {{ vm.projectId }}</li>
          </ul>
        </section>
        <section>
          <h5>Sandbox（{{ impact.sandboxes.length }}）</h5>
          <ul v-if="impact.sandboxes.length">
            <li v-for="sandbox in impact.sandboxes" :key="sandbox.id">{{ sandbox.name }} · {{ sandbox.interactive ? '有交互记录' : '无交互记录' }} · 项目 {{ sandbox.projectId }}</li>
          </ul>
        </section>
        <section>
          <h5>GPU 占用者（{{ impact.gpuHolders.length }}）</h5>
          <ul v-if="impact.gpuHolders.length">
            <li v-for="holder in impact.gpuHolders" :key="holder.resourceId">{{ holder.gpuClass }} · 资源 {{ holder.resourceId }} · 项目 {{ holder.projectId }}</li>
          </ul>
        </section>
        <section>
          <h5>剩余 Pod（{{ impact.remainingPods.length }}）</h5>
          <ul v-if="impact.remainingPods.length">
            <li v-for="pod in impact.remainingPods" :key="pod"><code>{{ pod }}</code></li>
          </ul>
        </section>
      </div>
      <section v-if="impact.blockers.length || receipt?.status === 'blocked'" class="blocked" data-testid="maintenance-blockers">
        <h5>疏散阻塞</h5>
        <ul v-if="impact.blockers.length"><li v-for="blocker in impact.blockers" :key="blocker">{{ blocker }}</li></ul>
        <p>若被 Pod 中断预算（PDB）阻止，请等待副本恢复，或联系工作负载负责人处理。不会强制删除，也不会自动继续。</p>
      </section>
      <p v-if="receipt?.status === 'cancelled'">已取消后续步骤。已完成的调度变更和已疏散的 Pod 不会回滚。</p>
      <p v-if="receipt?.status === 'succeeded' && receipt.operation === 'drain'">疏散操作已完成。维护结束并核实节点健康后，请单独预览并确认恢复调度。</p>
      <p v-if="stale && active" class="warning" role="alert">旧版本不能继续执行。请重新获取影响并再次预览；若无需继续，也可取消未完成的操作。</p>
      <template v-if="active && receipt">
        <p class="hint">每步版本有效期 10 分钟。每次只执行所确认的一步；查询回执不会续期。取消操作不会撤销已经执行的变更或自动恢复调度。</p>
        <template v-if="!stale && !uncertain">
          <p>{{ actions[receipt.operation].description }}</p>
          <section v-if="needsNotice" class="notice" aria-labelledby="notice-title">
            <h5 id="notice-title">本次操作必须关联提前至少 24 小时发布的维护公告</h5>
            <p v-if="impact.announceReason" class="hint">{{ impact.announceReason }}</p>
            <p>在<a href="/supervisor/announcements" target="_blank" rel="noopener">公告管理</a>勾选维护，正文单独一行填写 <code>{{ noticeMarker }}</code>。只可选择未撤回、处在生效时段且发布时间距开始至少 24 小时的公告。紧急原因不能替代提前公告。</p>
            <DiagnosticBanner v-if="noticeError" :diagnostic="noticeError" :retryable="false" />
            <div class="row">
              <label for="node-notice">维护公告</label>
              <select
                id="node-notice"
                v-model="announcementId"
                class="text-input"
                name="announcementId"
                required
                :disabled="busy !== '' || !notices.length"
                data-testid="node-notice"
              >
                <option value="" disabled>{{ notices.length ? '请选择公告' : '没有符合条件的公告' }}</option>
                <option v-for="notice in notices" :key="notice.id" :value="notice.id">{{ notice.title }} · {{ formatTimestamp(notice.startsAt) }} – {{ formatTimestamp(notice.endsAt) }}</option>
              </select>
              <button type="button" class="text-button small" :disabled="!!busy" @click="refreshNotices">刷新公告</button>
            </div>
          </section>
          <p v-else class="hint">本步预览不要求关联维护公告，执行时以服务端复核结果为准。</p>
        </template>
        <div v-if="!uncertain" class="row">
          <button type="button" class="outlined-button" :disabled="!!busy" data-testid="maintenance-cancel" @click="ask(true)">取消本次操作</button>
          <button
            v-if="!stale"
            type="button"
            class="filled-button"
            :disabled="!!busy || (needsNotice && !announcementId)"
            data-testid="maintenance-execute"
            @click="ask(false)"
          >{{ executeLabel }}</button>
        </div>
      </template>
      <template v-if="!active && !uncertain">
        <p>请选择操作以生成预览。只有在核对新影响并二次确认后，才会实际执行。</p>
        <div class="impact-grid">
          <section v-for="(action, key) in actions" :key="key" class="preview">
            <button type="button" class="outlined-button small" :disabled="!!busy" :data-testid="`preview-${key}`" @click="preview(key)">预览{{ action.label }}</button>
            <p class="hint">{{ action.description }}</p>
          </section>
        </div>
      </template>
    </template>
    <section v-if="diagnostics" class="notice" aria-labelledby="node-diagnostics-title">
      <h5 id="node-diagnostics-title">节点诊断 · 当前环境受管 Pod 事件</h5>
      <ul v-if="Object.keys(diagnostics.eventCounts).length">
        <li v-for="(count, reason) in diagnostics.eventCounts" :key="reason">{{ reason }}：{{ count }}</li>
      </ul>
      <p v-else class="hint">未记录事件。</p>
      <h5>我的执行尝试（最近 20 条）</h5>
      <p class="hint">不含预览和取消。尝试记录不代表最终结果，请查最新回执。查询历史不会执行任何步骤。</p>
      <p v-if="!diagnostics.operations.length">暂无执行记录。</p>
      <ul v-else>
        <li v-for="item in diagnostics.operations" :key="`${item.previewId}:${item.version}:${item.at}`">
          {{ formatTimestamp(item.at) }} · {{ actions[item.operation].label }} · 版本 {{ item.version }} · {{ statusLabel[item.status] ?? item.status }}
          <button
            type="button"
            class="text-button small"
            :disabled="!!busy"
            :aria-label="`查看回执：${actions[item.operation].label}，版本 ${item.version}，${formatTimestamp(item.at)}`"
            data-testid="diagnostic-receipt"
            @click="inspectReceipt(item.previewId)"
          >查看回执</button>
        </li>
      </ul>
      <p v-if="inspected" role="status" data-testid="diagnostic-status">
        最新回执 {{ inspected.previewId }} · {{ actions[inspected.operation].label }} · 版本 {{ inspected.version }} · {{ statusLabel[inspected.status] ?? inspected.status }}
        {{ inspected.detail }}
      </p>
    </section>
    <ConfirmDialog
      :open="!!pending"
      :title="pending?.title ?? ''"
      :description="pending?.description ?? ''"
      :confirm-text="pending?.confirmText ?? '确认'"
      cancel-text="返回，不执行"
      severity="warning"
      @cancel="pending = null"
      @confirm="confirm"
    />
  </section>
</template>
<script setup lang="ts">
import { computed, onScopeDispose, ref, shallowRef } from 'vue'
import { getNodeDiagnostics, getNodeImpact, getNodeOperation, listAnnouncements, requestNodeOperation } from '@labweaver/client-sdk'
import type { Announcement, GetNodeDiagnosticsResponse, NodeImpact, NodeOperation, OpNodeRequest, OpNodeResult } from '@labweaver/client-sdk'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import { useAuth } from '@/composables/useAuth'
import { diagnosticFromError, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { collectCursorPages } from '@/utils/cursorPagination'
import { formatTimestamp, idempotencyKey } from '@/utils/format'
import { actorIdFromProfile } from '@/utils/navigation'

const props = defineProps<{ nodeName: string }>()
const emit = defineEmits<{ busy: [busy: boolean]; forbidden: [diagnostic: DiagnosticViewModel] }>()
const actions = {
  cordon: { label: '暂停调度', description: '阻止新工作负载调度到此节点，不疏散现有 Pod。' },
  drain: { label: '安全疏散', description: '先暂停调度，逐个安全疏散；每次确认至多驱逐一个 Pod，可能中断用户会话。疏散后仍暂停调度。' },
  uncordon: { label: '恢复调度', description: '允许新工作负载调度到此节点，不会将已疏散的 Pod 自动迁回。请先确认维护完成、节点健康。' },
} satisfies Record<NodeOperation, { label: string; description: string }>
const statusLabel: Record<string, string> = {
  preview: '仅预览，未执行', blocked: '受阻，未完成', in_progress: '进行中，等待手动继续',
  succeeded: '已成功', cancelled: '已取消', failed: '执行失败',
}
const busy = ref('')
const failure = shallowRef<DiagnosticViewModel | null>(null)
const impact = shallowRef<NodeImpact | null>(null)
const receipt = shallowRef<OpNodeResult | null>(null)
const diagnostics = shallowRef<GetNodeDiagnosticsResponse | null>(null)
const inspected = shallowRef<OpNodeResult | null>(null)
const receiptId = ref('')
const stale = ref(false)
const uncertain = ref(false)
const active = computed(() => !!receipt.value && ['preview', 'blocked', 'in_progress'].includes(receipt.value.status))
const executeLabel = computed(() => {
  const current = receipt.value
  if (!current) return ''
  if (current.status === 'preview') return `执行${actions[current.operation].label}`
  return current.operation === 'drain' ? '继续疏散一步' : `继续${actions[current.operation].label}`
})
const needsNotice = computed(() => receipt.value?.impact.requiresAnnounce === true)
const noticeMarker = computed(() => `[node:${props.nodeName}:${receipt.value?.operation}]`)
const notices = shallowRef<Announcement[]>([])
const announcementId = ref('')
const noticeError = shallowRef<DiagnosticViewModel | null>(null)
const pending = shallowRef<{ title: string; description: string; confirmText: string; body: OpNodeRequest } | null>(null)
const actor = actorIdFromProfile(useAuth().user.value?.profile)
const storageKey = actor && `labweaver.node-maintenance:${actor}:${props.nodeName}`
const validity = 10 * 60 * 1000
const path = { nodeName: props.nodeName }
let disposed = false
let expiresAt = 0
let expiryTimer: ReturnType<typeof setTimeout> | undefined
onScopeDispose(() => {
  disposed = true
  clearTimeout(expiryTimer)
})

// Persist only the actor-scoped locator and local deadline, never permissions or executable requests.
function recall(): string {
  if (!storageKey) return ''
  try {
    const value = window.sessionStorage.getItem(storageKey)
    if (!value) return ''
    const [id, deadline] = value.split(':')
    expiresAt = Number(deadline)
    return id
  } catch {
    return ''
  }
}
function remember(id: string) {
  receiptId.value = id
  if (!storageKey) return
  try {
    if (id) window.sessionStorage.setItem(storageKey, `${id}:${expiresAt}`)
    else window.sessionStorage.removeItem(storageKey)
  } catch {
    // A blocked session store still allows in-page receipt queries.
  }
}
function eligible(notice: Announcement) {
  const now = Date.now()
  const start = Date.parse(notice.startsAt)
  return notice.disruptive && !notice.withdrawnAt && start <= now && now < Date.parse(notice.endsAt)
    && start - Date.parse(notice.createdAt) >= 86_400_000
    && notice.body.split(/\r?\n/).some((line) => line.trim() === noticeMarker.value)
}
async function loadNotices() {
  noticeError.value = null
  const previous = announcementId.value || receipt.value?.announcementId
  announcementId.value = ''
  notices.value = []
  try {
    const page = await collectCursorPages((cursor) => listAnnouncements({ query: { limit: 100, ...(cursor ? { cursor } : {}) } }))
    notices.value = page.items.filter(eligible)
    if (previous && notices.value.some((item) => item.id === previous)) announcementId.value = previous
  } catch (error) {
    noticeError.value = diagnosticFromError(error, 'NODE_ANNOUNCEMENTS_FAILED', '无法核对维护公告，请刷新公告。')
  }
}
function refreshNotices() {
  void run('正在核对维护公告…', loadNotices)
}
async function run(label: string, task: () => Promise<void>) {
  if (busy.value || pending.value) return
  busy.value = label
  failure.value = null
  emit('busy', true)
  try {
    await task()
  } catch (error) {
    const diagnostic = diagnosticFromError(error, 'NODE_MAINTENANCE_FAILED', '请求未能完成，请核对影响和最新回执。')
    if (diagnostic.status === 403 || diagnostic.code === 'node_admin_elsewhere' || diagnostic.code === 'node_admin_stage_required') {
      emit('forbidden', diagnostic)
      return
    }
    if (diagnostic.status === 409 || diagnostic.status === 412) {
      stale.value = true
      expiresAt = 0
      remember(receiptId.value)
      diagnostic.nextStep = '请核对公告窗口和节点状态。若版本过期、节点或影响发生变化，请重新获取影响并再次预览。'
    }
    failure.value = diagnostic
  } finally {
    busy.value = ''
    emit('busy', false)
  }
}
function readDiagnostics() {
  void run('正在读取诊断信息…', async () => {
    inspected.value = null
    diagnostics.value = null
    const result = await getNodeDiagnostics({ path })
    if (result.error) throw result.error
    diagnostics.value = result.data
  })
}
function inspectReceipt(id: string) {
  void run('正在核对历史操作回执…', async () => {
    inspected.value = null
    const result = await getNodeOperation({ path: { ...path, id } })
    if (result.error) throw result.error
    inspected.value = result.data
    if (id === receipt.value?.previewId) await applyReceipt(result.data)
  })
}
function readImpact() {
  void run('正在读取节点影响…', async () => {
    clearTimeout(expiryTimer)
    receipt.value = null
    impact.value = null
    announcementId.value = ''
    stale.value = false
    const result = await getNodeImpact({ path })
    if (result.error) throw result.error
    impact.value = result.data
  })
}
function readReceipt() {
  void run('正在查询回执…', async () => {
    const result = await getNodeOperation({ path: { ...path, id: receiptId.value } })
    if (result.error) {
      if (result.error.status === 404) {
        remember('')
        receipt.value = null
        uncertain.value = false
      } else uncertain.value = true
      throw result.error
    }
    await applyReceipt(result.data)
  })
}
async function applyReceipt(result: OpNodeResult, submittedAt?: number) {
  if (disposed) return
  if (result.impact.node !== props.nodeName || !result.previewId || !result.version || !actions[result.operation]) {
    failure.value = makeDiagnostic('NODE_RECEIPT_INVALID', '回执与节点或操作不符，无法执行。请重新获取影响。')
    receipt.value = null
    return
  }
  receipt.value = result
  impact.value = result.impact
  uncertain.value = false
  // Only a posted step gets a new validity window. Queries and reopening do not renew it.
  clearTimeout(expiryTimer)
  if (submittedAt !== undefined) expiresAt = submittedAt + validity
  remember(result.previewId)
  stale.value = active.value && !(expiresAt > Date.now())
  if (active.value && !stale.value) {
    expiryTimer = setTimeout(() => {
      stale.value = true
      if (!pending.value?.body.cancel) pending.value = null
    }, expiresAt - Date.now())
  }
  if (active.value && needsNotice.value && !stale.value) await loadNotices()
  else announcementId.value = ''
}
function preview(operation: NodeOperation) {
  if (active.value || uncertain.value || !impact.value) return
  void send({ operation, confirm: false })
}
function send(body: OpNodeRequest) {
  return run(body.confirm ? '正在提交当前步骤…' : body.cancel ? '正在取消操作…' : '正在生成预览…', async () => {
    const submittedAt = Date.now()
    if (body.confirm || body.cancel) uncertain.value = true
    const result = await requestNodeOperation({ path, headers: { 'Idempotency-Key': idempotencyKey() }, body })
    if (result.error) {
      if (result.error.status >= 400 && result.error.status < 500) uncertain.value = false
      throw result.error
    }
    await applyReceipt(result.data, submittedAt)
  })
}
function selectedNotice() {
  return notices.value.find((notice) => notice.id === announcementId.value && eligible(notice))
}
function ask(cancel: boolean) {
  const current = receipt.value
  if (!current || !active.value || busy.value || pending.value || uncertain.value || (stale.value && !cancel)) return
  const { operation, previewId, version } = current
  const notice = needsNotice.value && !cancel ? selectedNotice() : null
  if (!cancel && needsNotice.value && !notice) {
    noticeError.value = makeDiagnostic('NODE_ANNOUNCEMENT_EXPIRED', '请选择处在有效期内、与节点和操作匹配的维护公告。')
    return
  }
  const action = actions[operation]
  const summary = current.impact
  pending.value = {
    title: `${cancel ? `取消${action.label}` : executeLabel.value}？`,
    description: `${props.nodeName} · 版本 ${version} · ${summary.vms.length} 台 VM、${summary.sandboxes.length} 个 Sandbox、${summary.gpuHolders.length} 个 GPU 占用者、剩余 ${summary.remainingPods.length} 个 Pod。${cancel ? '取消只终止后续步骤，已完成的操作不会回滚。' : action.description}${notice ? `公告：「${notice.title}」。` : ''}`,
    confirmText: cancel ? '确认取消操作' : `确认${executeLabel.value}`,
    body: { operation, previewId, version, confirm: !cancel, ...(cancel ? { cancel: true } : {}), ...(notice ? { announcementId: notice.id } : {}) },
  }
}
function confirm() {
  const request = pending.value
  pending.value = null
  if (!request || busy.value || !active.value || uncertain.value || (stale.value && !request.body.cancel)) return
  if (request.body.confirm && Date.now() >= expiresAt) {
    stale.value = true
    return
  }
  if (request.body.confirm && needsNotice.value && !selectedNotice()) {
    noticeError.value = makeDiagnostic('NODE_ANNOUNCEMENT_EXPIRED', '公告窗口已结束，请刷新公告并重新预览。')
    return
  }
  void send(request.body)
}
receiptId.value = recall()
if (receiptId.value) readReceipt()
else readImpact()
</script>
<style scoped>
.maintenance, .notice, .preview, .blocked { display: grid; gap: var(--space-3); min-inline-size: 0; }
.maintenance { padding-block-start: var(--space-4); border-block-start: 1px solid var(--md-sys-color-outline-variant); font: var(--md-sys-body-medium); }
.row { display: flex; align-items: center; flex-wrap: wrap; gap: var(--space-2); }
h4 { font: var(--md-sys-title-medium); }
h5 { font: var(--md-sys-title-small); }
.hint, ul { font: var(--md-sys-body-small); color: var(--md-sys-color-on-surface-variant); }
.impact-grid { display: grid; gap: var(--space-3); grid-template-columns: repeat(auto-fit, minmax(min(13rem, 100%), 1fr)); }
.impact-grid > section, .notice, .blocked { min-inline-size: 0; padding: var(--space-3); background: var(--md-sys-color-surface-container-low); border-radius: var(--md-sys-shape-medium); }
.preview { align-content: start; }
.blocked, .warning { color: var(--md-sys-color-error); }
ul { padding-inline-start: var(--space-4); }
.text-input { flex: 1 1 18rem; min-inline-size: 0; }
</style>
