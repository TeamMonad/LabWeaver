<template>
  <details
    class="md-card containers"
    @toggle="onToggle"
  >
    <summary>本项目独立容器</summary>
    <div class="lw-form">
      <div class="lw-actions">
        <p class="lw-hint">
          不含工作区成员、Sandbox 和课程环境。{{ writable ? '导出前请保存文件并停止容器。' : '仅项目编辑者可以停止容器和导出文件。' }}
        </p>
        <button
          type="button"
          class="text-button small"
          :disabled="loading || busy"
          @click="load"
        >
          刷新
        </button>
      </div>
      <DiagnosticBanner
        v-if="listError"
        :diagnostic="listError"
        @retry="load"
      />
      <OperationTracker
        v-if="operation"
        :status-url="operation.statusUrl"
        label="停止容器"
        @done="onStopped"
      />
      <DiagnosticBanner
        v-if="stopError"
        :diagnostic="stopError"
        :retryable="false"
      />
      <AsyncStateView
        :state="containers"
        empty-text="当前项目还没有独立容器。"
        @retry="load"
      >
        <template #success="{ data }">
          <DataTable
            :rows="data"
            :columns="columns"
            key-field="resourceId"
            aria-label="本项目独立容器"
          >
            <template #resourceId="{ row }">
              <code>{{ row.resourceId }}</code>
            </template>
            <template #status="{ row }">
              <GcpStatusPill
                :state="row.status"
                :label="resourceStateLabel(row)"
                size="sm"
              />
            </template>
            <template #createdAt="{ row }">
              {{ formatTimestamp(row.createdAt) }}
            </template>
            <template #actions="{ row }">
              <div
                v-if="writable"
                class="lw-actions"
              >
                <button
                  v-if="row.status === 'ready'"
                  type="button"
                  class="text-button small"
                  :aria-label="`停止容器 ${row.resourceId}`"
                  :disabled="busy || loading"
                  @click="stopTarget = row.resourceId"
                >
                  停止
                </button>
                <ResourceExport
                  :project-id="projectId"
                  :resource="row"
                  :disabled="busy || loading"
                  @refresh="load"
                />
              </div>
              <span v-else>只读</span>
            </template>
          </DataTable>
        </template>
      </AsyncStateView>
    </div>
    <ConfirmDialog
      :open="!!stopTarget && writable"
      title="停止独立容器？"
      :description="`将中断容器 ${stopTarget} 中的进程和终端。请先保存文件。停止后不会自动导出。`"
      confirm-text="停止容器"
      @cancel="stopTarget = null"
      @confirm="stop"
    />
  </details>
</template>
<script setup lang="ts">
import { computed, onBeforeUnmount, ref, shallowRef } from 'vue'
import { listResources, stopResource, type AcceptedOperation, type Resource } from '@labweaver/client-sdk'
import { accountDisabled } from '@/api/accountDisabled'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import OperationTracker from '@/components/common/OperationTracker.vue'
import ResourceExport from './ResourceExport.vue'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { collectCursorPages } from '@/utils/cursorPagination'
import { formatTimestamp, idempotencyKey } from '@/utils/format'
import { isProjectContainer } from '@/utils/resourceExport'
import { resourceStateLabel } from '@/utils/workspace'
import type { StatusSnapshot } from '@/utils/statusUrl'

const props = defineProps<{ projectId: string; writable: boolean }>()
const columns = [
  { key: 'resourceId', title: '容器 ID' },
  { key: 'status', title: '状态' },
  { key: 'createdAt', title: '创建时间' },
  { key: 'actions', title: '操作' },
]
const containers = shallowRef<AsyncState<Resource[]>>({ kind: 'idle' })
const loading = ref(false)
const listError = shallowRef<DiagnosticViewModel>()
const stopTarget = ref<string | null>(null)
const stopping = ref(false)
const stopError = shallowRef<DiagnosticViewModel>()
const operation = shallowRef<AcceptedOperation>()
const busy = computed(() => stopping.value || !!operation.value)
const lifetime = new AbortController()
onBeforeUnmount(() => lifetime.abort())
function onToggle(event: Event) {
  if ((event.target as HTMLDetailsElement).open && containers.value.kind === 'idle') void load()
}
async function load() {
  if (loading.value || busy.value) return
  const projectId = props.projectId
  loading.value = true
  listError.value = undefined
  if (containers.value.kind !== 'success') containers.value = { kind: 'loading' }
  try {
    const page = await collectCursorPages((cursor) => listResources({
      query: { projectId, ownerId: projectId, kind: 'container', limit: 200, ...(cursor ? { cursor } : {}) },
      signal: lifetime.signal,
    }))
    const data = page.items.filter((resource) => isProjectContainer(resource, projectId))
    containers.value = data.length ? { kind: 'success', data } : { kind: 'empty' }
  } catch (error) {
    const diagnostic = diagnosticFromError(error, 'CONTAINERS_LIST_FAILED', '读取独立容器失败。')
    if (containers.value.kind === 'success') listError.value = diagnostic
    else containers.value = { kind: 'error', diagnostic }
  } finally {
    loading.value = false
  }
}
async function stop() {
  const id = stopTarget.value
  stopTarget.value = null
  if (!id || !props.writable || accountDisabled.value || busy.value || loading.value || containers.value.kind !== 'success'
    || !containers.value.data.some((row) => row.resourceId === id && row.status === 'ready')) return
  stopping.value = true
  stopError.value = undefined
  try {
    const result = await stopResource({ path: { id }, headers: { 'Idempotency-Key': idempotencyKey() } })
    if (result.error) throw result.error
    operation.value = result.data
  } catch (error) {
    stopError.value = diagnosticFromError(error, 'CONTAINER_STOP_FAILED', '停止请求未确认，请先刷新容器状态。')
  } finally {
    stopping.value = false
  }
}
function onStopped(snapshot: StatusSnapshot) {
  operation.value = undefined
  if (!snapshot.succeeded) stopError.value = diagnosticFromError(snapshot.resourceOperation, 'CONTAINER_STOP_FAILED', '停止容器未完成。')
  void load()
}
</script>
<style scoped>
.containers { min-width: 0; padding: var(--space-5); }
summary { cursor: pointer; font: var(--md-sys-title-medium); }
.lw-form { margin-top: var(--space-3); }
</style>
