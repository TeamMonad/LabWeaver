<template>
  <div class="vms-admin-view">
    <header class="page-header">
      <h1>虚拟机</h1>
      <p>全平台的 VM。可以停止或删除任何项目的 VM，并打开它的控制台。删除会同时删除系统盘，不可恢复；操作会记入审计。</p>
    </header>

    <div class="list-header">
      <h2>VM 列表</h2>
      <button type="button" class="text-button small" @click="load()">刷新</button>
    </div>
    <AsyncStateView :state="vms" empty-text="平台上还没有 VM。" @retry="load()">
      <template #success="{ data }">
        <DataTable :columns="columns" :rows="data" aria-label="全平台 VM">
          <template #resourceId="{ row }"><code :title="row.resourceId">{{ shortId(row.resourceId) }}</code></template>
          <template #status="{ row }"><GcpStatusPill :state="row.status" :label="vmStateLabel(row)" size="sm" /></template>
          <template #node="{ row }">{{ row.observation?.nodeName ?? '—' }}</template>
          <template #gpu="{ row }">{{ vmGpuLabel(row) }}</template>
          <template #project="{ row }">{{ projectName(row.projectId) }}</template>
          <template #actions="{ row }">
            <OperationTracker
              v-if="operations[row.resourceId]"
              :status-url="operations[row.resourceId].statusUrl"
              :label="operations[row.resourceId].label"
              @done="(snapshot) => onDone(row.resourceId, snapshot)"
            />
            <span v-else-if="row.status === 'deleted'" class="row-actions">—</span>
            <span v-else class="row-actions">
              <RouterLink class="text-button small" :to="consoleLink(row)" :data-testid="`vm-console-${row.resourceId}`">打开控制台</RouterLink>
              <button type="button" class="text-button small" :disabled="row.status !== 'ready'" @click="stop(row)">停止</button>
              <button type="button" class="text-button small error" :disabled="row.status === 'deleting'" @click="pendingDelete = row">删除</button>
            </span>
          </template>
        </DataTable>
        <div v-if="nextCursor" class="load-more">
          <button type="button" class="outlined-button small" @click="loadMore">加载更多</button>
        </div>
      </template>
    </AsyncStateView>
    <DiagnosticBanner v-if="actionDiagnostic" :diagnostic="actionDiagnostic" />

    <ConfirmDialog
      :open="pendingDelete !== null"
      title="删除 VM？"
      :description="`删除项目 ${pendingDelete ? projectName(pendingDelete.projectId) : ''} 的 VM ${pendingDelete ? shortId(pendingDelete.resourceId) : ''}。VM 和系统盘一并删除，数据不可恢复。`"
      confirm-text="删除"
      severity="error"
      @confirm="runDelete"
      @cancel="pendingDelete = null"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, reactive, ref, shallowRef } from 'vue'
import { RouterLink } from 'vue-router'
import { deleteResource, getResource, listResources, stopResource } from '@labweaver/client-sdk'
import type { Resource } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import GcpStatusPill from '@/components/common/GcpStatusPill.vue'
import OperationTracker from '@/components/common/OperationTracker.vue'
import { useProjects } from '@/composables/useProjects'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { readCursorPage } from '@/utils/cursorPagination'
import { idempotencyKey, shortId } from '@/utils/format'
import type { StatusSnapshot } from '@/utils/statusUrl'
import { vmGpuLabel, vmStateLabel } from '@/utils/vms'

const projects = useProjects()
const vms = ref<AsyncState<Resource[]>>({ kind: 'idle' })
const nextCursor = ref<string | null>(null)
const actionDiagnostic = ref<DiagnosticViewModel | null>(null)
const pendingDelete = shallowRef<Resource | null>(null)
const operations = reactive<Record<string, { statusUrl: string; label: string }>>({})
let seen = new Set<string>()

const columns: DataTableColumn[] = [
  { key: 'resourceId', title: 'VM' },
  { key: 'status', title: '状态' },
  { key: 'node', title: '节点' },
  { key: 'gpu', title: 'GPU' },
  { key: 'project', title: '项目' },
  { key: 'actions', title: '操作' },
]

const projectNames = computed(() => new Map(projects.projects.kind === 'success' ? projects.projects.data.map((project) => [project.id, project.name]) : []))

function projectName(id: string) {
  return projectNames.value.get(id) ?? shortId(id)
}

function consoleLink(vm: Resource) {
  return { path: `/resources/vms/${vm.resourceId}`, query: { projectId: vm.projectId, tab: 'vnc' } }
}

/** Without `projectId` Resource lists every project the caller can see; a platform admin sees all. */
function page(cursor: string | undefined) {
  return listResources({ query: { kind: 'vm', limit: 50, ...(cursor ? { cursor } : {}) } })
}

async function load() {
  seen = new Set<string>()
  vms.value = { kind: 'loading', message: '加载 VM…' }
  try {
    const result = await readCursorPage(page, undefined, seen)
    nextCursor.value = result.nextCursor
    vms.value = result.items.length > 0 ? { kind: 'success', data: result.items } : { kind: 'empty' }
  } catch (error) {
    vms.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'ADMIN_VM_LIST_FAILED', '加载 VM 失败。') }
  }
}

async function loadMore() {
  const cursor = nextCursor.value
  const loaded = vms.value
  if (!cursor || loaded.kind !== 'success') return
  try {
    const result = await readCursorPage(page, cursor, seen)
    nextCursor.value = result.nextCursor
    vms.value = { kind: 'success', data: [...loaded.data, ...result.items] }
  } catch (error) {
    actionDiagnostic.value = diagnosticFromError(error, 'ADMIN_VM_LIST_MORE_FAILED', '加载更多 VM 失败。')
  }
}

async function stop(vm: Resource) {
  actionDiagnostic.value = null
  const result = await stopResource({ path: { id: vm.resourceId }, headers: { 'Idempotency-Key': idempotencyKey() } })
  if (result.error) {
    actionDiagnostic.value = adminFailure(result.error, 'ADMIN_VM_STOP_FAILED', '停止 VM 失败。').diagnostic
    return
  }
  operations[vm.resourceId] = { statusUrl: result.data.statusUrl, label: '停止' }
}

async function runDelete() {
  const vm = pendingDelete.value
  pendingDelete.value = null
  if (!vm) return
  actionDiagnostic.value = null
  const result = await deleteResource({ path: { id: vm.resourceId }, headers: { 'Idempotency-Key': idempotencyKey() } })
  if (result.error) {
    actionDiagnostic.value = adminFailure(result.error, 'ADMIN_VM_DELETE_FAILED', '删除 VM 失败。').diagnostic
    return
  }
  operations[vm.resourceId] = { statusUrl: result.data.statusUrl, label: '删除' }
}

async function onDone(resourceId: string, snapshot: StatusSnapshot) {
  const label = operations[resourceId]?.label ?? '操作'
  delete operations[resourceId]
  if (!snapshot.succeeded) actionDiagnostic.value = diagnosticFromError(snapshot.result, 'ADMIN_VM_OPERATION_FAILED', `${label}未完成。`, false)
  const refreshed = await getResource({ path: { id: resourceId } })
  if (vms.value.kind !== 'success') return
  vms.value = {
    kind: 'success',
    data: refreshed.error
      ? vms.value.data.filter((vm) => vm.resourceId !== resourceId)
      : vms.value.data.map((vm) => (vm.resourceId === resourceId ? refreshed.data : vm)),
  }
}

void load()
</script>

<style scoped>
.vms-admin-view {
  display: grid;
  gap: var(--space-4);
  max-width: var(--content-max-width);
  margin: 0 auto;
}

.page-header h1 {
  font: var(--md-sys-headline-small);
}

.page-header p {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}

.list-header,
.row-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}

.list-header {
  justify-content: space-between;
}

.list-header h2 {
  font: var(--md-sys-title-medium);
}

.load-more {
  display: flex;
  justify-content: center;
  margin-top: var(--space-3);
}
</style>
