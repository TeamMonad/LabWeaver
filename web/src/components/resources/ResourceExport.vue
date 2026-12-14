<template>
  <span
    v-if="source?.unsupported"
    class="lw-hint"
  >附加卷或子目录挂载不支持导出</span>
  <template v-else-if="source?.filename">
    <button
      type="button"
      class="text-button small"
      :aria-label="`${buttonText} · ${name || resource.resourceId}`"
      :data-testid="`resource-export-${resource.resourceId}`"
      @click="open = true"
    >
      {{ buttonText }}
    </button>
    <FormDialog
      :open="open"
      :title="isVm ? '导出 VM 系统盘' : '导出容器工作目录'"
      :busy="submitting || downloading"
      @close="open = false"
    >
      <div class="export-info">
        <p>{{ name ? `${name} · ` : '' }}<code>{{ resource.resourceId }}</code></p>
        <p v-if="isVm">
          仅导出系统盘（<code>system.qcow2</code>），不含数据盘、共享目录或运行中的内存。
          请先保存文件，在虚拟机内正常关机，再点「停止」，等待虚拟机实例完全退出。
        </p>
        <p v-else>
          仅将 <code>/workspace</code> 中的文件打包为 <code>workspace.tar.gz</code>，不含容器镜像和其他目录。请先保存文件并停止容器。
        </p>
        <template v-if="source.sharedId">
          <p class="warning">
            将导出整个项目共享目录，可能包含其他成员的文件。请先与项目成员确认，并停止所有挂载该目录的写入者，包括其他工作区的机器。
          </p>
          <DiagnosticBanner
            v-if="volumeError"
            :diagnostic="volumeError"
            @retry="checkVolume"
          />
          <p v-else-if="!volume">
            正在核对共享卷…
          </p>
        </template>
        <p>
          导出产物保留 <strong>7 天</strong>。请先移除不应分享的凭据和敏感文件。
        </p>
        <p class="lw-hint">
          {{ capacity ? `源盘容量 ${capacity} GiB，请按此预留下载空间。` : '无法预估文件大小，请预留足够的下载空间。' }}
          实际体积取决于已用空间和压缩效果。平台不提供导出报价。
          停机后原盘仍可能产生存储费{{ capacity ? `，每小时约为 ${capacity} GiB × 项目存储小时单价` : '' }}，以账单为准。
        </p>
        <p
          v-if="resource.status !== 'stopped'"
          class="warning"
        >
          当前仍在运行，不能导出。此操作不会自动停机。
        </p>
        <p
          v-else-if="disabled"
          class="lw-hint"
        >
          请等待其他变更结束后再导出。
        </p>
        <div
          v-if="receipt"
          class="lw-form"
        >
          <p>操作 ID：<code>{{ receipt.operationId }}</code></p>
          <OperationStatus
            v-if="follower.state.kind !== 'done'"
            :state="follower.state"
            label="导出"
            @retry="follower.retry()"
          />
          <p
            v-else-if="artifactId"
            role="status"
          >
            导出已完成。产物 ID：<code>{{ artifactId }}</code>
          </p>
          <p
            v-if="tracking"
            class="lw-hint"
          >
            可关闭对话框，稍后从该资源继续查看进度。导出期间请勿启动或删除资源。
          </p>
        </div>
        <DiagnosticBanner
          v-if="failure"
          :diagnostic="failure"
          :retryable="false"
        />
        <p v-if="pendingKey && !submitting">
          上次请求未确认。重试沿用原请求，不会重复创建导出。
        </p>
        <ExportDownloads
          :resource="resource"
          :filename="source.filename"
          :artifact-id="artifactId"
          @transferring="downloading = $event"
        />
      </div>
      <template #actions>
        <button
          type="button"
          class="text-button"
          :disabled="submitting || downloading"
          @click="open = false"
        >
          关闭
        </button>
        <button
          v-if="!tracking && !canSubmit && !submitting && !downloading"
          type="button"
          class="tonal-button"
          @click="refresh"
        >
          刷新状态
        </button>
        <button
          v-else-if="!tracking"
          type="button"
          class="filled-button"
          :disabled="!canSubmit"
          data-testid="resource-export-confirm"
          @click="submit"
        >
          {{ submitting ? '正在提交…' : pendingKey ? '重试原请求' : failure ? '重新导出' : artifactId ? '再次导出' : '确认导出' }}
        </button>
      </template>
    </FormDialog>
  </template>
</template>
<script setup lang="ts">
import { computed, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import { exportResource, getResource, type AcceptedOperation, type Resource } from '@labweaver/client-sdk'
import { accountDisabled } from '@/api/accountDisabled'
import { sessionActor, sessionEpoch } from '@/api/session'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import FormDialog from '@/components/common/FormDialog.vue'
import OperationStatus from '@/components/common/OperationStatus.vue'
import ExportDownloads from './ExportDownloads.vue'
import { useOperationFollower } from '@/composables/useOperationFollower'
import { diagnosticFromError, extractProblemDetails, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { idempotencyKey } from '@/utils/format'
import { clearPendingCommand, readPendingCommand, writePendingCommand } from '@/utils/pendingCommands'
import { exportSource, sharedExportVolume } from '@/utils/resourceExport'
import { parseStatusUrl, type StatusSnapshot } from '@/utils/statusUrl'

const props = defineProps<{ resource: Resource; projectId: string; name?: string; workspaceId?: string; disabled?: boolean }>()
const emit = defineEmits<{ refresh: [] }>()
const source = computed(() => accountDisabled.value ? null : exportSource(props.resource, props.projectId, props.workspaceId))
const isVm = computed(() => props.resource.kind === 'vm')
const open = ref(false)
const submitting = ref(false)
const downloading = ref(false)
const receipt = shallowRef<AcceptedOperation>()
const pendingKey = ref('')
const artifactId = ref('')
const failure = shallowRef<DiagnosticViewModel>()
const volume = shallowRef<Record<string, unknown> | null>(null)
const volumeError = shallowRef<DiagnosticViewModel>()
const capacity = computed(() => {
  const size = volume.value?.diskGiB ?? source.value?.capacity
  return typeof size === 'number' && size > 0 ? size : null
})
const follower = useOperationFollower(onDone)
const tracking = computed(() => follower.state.kind === 'following' || follower.state.kind === 'error')
const buttonText = computed(() => {
  if (submitting.value || follower.state.kind === 'following') return '导出中…'
  if (follower.state.kind === 'error' || failure.value || pendingKey.value) return '查看导出问题'
  return artifactId.value ? '下载导出产物' : '导出与下载'
})
const canSubmit = computed(() => !!source.value?.filename && !submitting.value && !downloading.value && !tracking.value && !props.disabled
  && failure.value?.status !== 403 && props.resource.status === 'stopped' && (!source.value.sharedId || !!volume.value))
const scope = computed(() => `resource-export:${props.resource.projectId}:${props.resource.resourceId}`)
let generation = 0
let commandKey = ''
let volumeRead: AbortController | undefined
function remember(data: AcceptedOperation | null) {
  const actor = sessionActor()
  if (actor) writePendingCommand(actor, scope.value, { fingerprint: scope.value, idempotencyKey: commandKey, data })
}
function forget() {
  const actor = sessionActor()
  if (actor) clearPendingCommand(actor, scope.value, commandKey)
  pendingKey.value = ''
}
function follow(data: AcceptedOperation) {
  const target = parseStatusUrl(data.statusUrl)
  if (target?.kind !== 'resource-operation' || target.id !== data.operationId) {
    failure.value = makeDiagnostic('EXPORT_RECEIPT_INVALID', '无法核对导出回执，请重试原请求或联系管理员。')
    return
  }
  pendingKey.value = ''
  receipt.value = data
  remember(data)
  follower.follow(data.statusUrl)
}
function onDone(snapshot: StatusSnapshot) {
  const operation = snapshot.resourceOperation
  const { projectId, resourceId } = props.resource
  if (!operation || operation.operationId !== receipt.value?.operationId || operation.projectId !== projectId
    || operation.resourceId !== resourceId || operation.action !== 'export') {
    failure.value = makeDiagnostic('EXPORT_RECEIPT_INVALID', '操作与导出请求不符。请核对操作 ID 并联系管理员。')
    pendingKey.value = commandKey
    return
  }
  forget()
  if (!snapshot.succeeded) {
    failure.value = diagnosticFromError(operation, 'EXPORT_FAILED', '导出未完成。请核对停机状态和存储后重新导出。', false)
    return
  }
  const result = operation.result
  if (!result || typeof result !== 'object' || Array.isArray(result) || typeof result.artifactId !== 'string' || !result.artifactId) {
    failure.value = makeDiagnostic('EXPORT_ARTIFACT_MISSING', '导出操作已结束，但未返回产物 ID。请查看历史导出或联系管理员。')
    return
  }
  artifactId.value = result.artifactId
}
async function submit() {
  if (!canSubmit.value) return
  const current = generation
  submitting.value = true
  failure.value = undefined
  follower.reset()
  receipt.value = undefined
  artifactId.value = ''
  commandKey = pendingKey.value || idempotencyKey()
  pendingKey.value = commandKey
  remember(null)
  try {
    const result = await exportResource({ path: { id: props.resource.resourceId }, headers: { 'Idempotency-Key': commandKey } })
    if (current !== generation) return
    if (result.error !== undefined) throw extractProblemDetails(result.error) ?? result
    follow(result.data)
  } catch (error) {
    if (current !== generation) return
    const diagnostic = diagnosticFromError(error, 'EXPORT_REQUEST_FAILED', '未收到导出回执。')
    const status = diagnostic.status ?? (error as { status?: number })?.status
    if (status && status >= 400 && status < 500 && status !== 408) forget()
    if (status === 403) diagnostic.nextStep = '需要项目编辑权限，不能导出私有、代理或评分资源。请联系项目所有者。'
    if (status === 409) {
      diagnostic.nextStep = source.value?.sharedId
        ? '请停止同项目所有挂载此共享目录的写入者，等待变更结束。仅支持本地共享目录，不支持额外卷。'
        : '请保存文件并停止资源。等待实例完全退出、其他变更结束后再试。'
    }
    failure.value = diagnostic
  } finally {
    if (current === generation) submitting.value = false
  }
}
async function checkVolume() {
  volumeRead?.abort()
  volume.value = null
  volumeError.value = undefined
  const id = source.value?.sharedId
  if (!open.value || !id) return
  volumeRead = new AbortController()
  const { signal } = volumeRead
  const result = await getResource({ path: { id }, signal })
  if (signal.aborted) return
  if (result.error) {
    volumeError.value = diagnosticFromError(result.error, 'EXPORT_VOLUME_READ_FAILED', '读取共享卷失败，暂不能导出。')
    return
  }
  volume.value = sharedExportVolume(result.data, props.resource, id)
  if (!volume.value) volumeError.value = makeDiagnostic('EXPORT_VOLUME_UNSUPPORTED', '仅支持同项目、同集群的本地共享卷。')
}
function refresh() {
  failure.value = undefined
  emit('refresh')
  void checkVolume()
}
watch([open, () => source.value?.sharedId], checkVolume)
watch([scope, sessionEpoch, () => source.value?.filename], () => {
  generation++
  open.value = false
  submitting.value = false
  downloading.value = false
  follower.reset()
  receipt.value = undefined
  artifactId.value = ''
  failure.value = undefined
  const actor = sessionActor()
  const saved = actor && source.value?.filename ? readPendingCommand<AcceptedOperation | null>(actor, scope.value) : null
  pendingKey.value = saved?.idempotencyKey ?? ''
  commandKey = pendingKey.value
  if (saved?.data) follow(saved.data)
}, { immediate: true })
onBeforeUnmount(() => {
  generation++
  volumeRead?.abort()
})
</script>
<style scoped>
.export-info { display: grid; gap: var(--space-3); overflow-wrap: anywhere; }
.warning { color: var(--md-sys-color-warning); }
</style>
