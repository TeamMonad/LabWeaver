<template>
  <section class="md-card lw-card flow-panel" aria-labelledby="flow-title">
    <div class="flow-header">
      <h2 id="flow-title">全站审计 · 实验网络流量</h2>
      <button type="button" class="text-button small" :disabled="loading" @click="load()">刷新审计记录</button>
    </div>
    <p class="hint">仅平台管理员可见，范围不限于我的设备。按时间从新到旧显示连接元数据，不显示通信内容或凭证。「未关联」表示记录中没有对应标识。</p>
    <AsyncStateView :state="flows" empty-text="暂无实验网络流量记录。" @retry="load()">
      <template #success="{ data }">
        <DataTable class="flow-table" :columns="columns" :rows="data" aria-label="全站网络流量记录">
          <template #at="{ row }">{{ formatTimestamp(row.at) }}</template>
          <template #nodeId="{ row }">
            <div>设备 <code>{{ row.nodeId ?? '未关联' }}</code></div>
            <div>用户 <code>{{ row.subject ?? '未关联' }}</code></div>
          </template>
          <template #srcIp="{ row }"><code>{{ row.srcIp }}</code></template>
          <template #projectId="{ row }">
            <div>项目 <code>{{ row.projectId ?? '未关联' }}</code></div>
            <div>资源 <code>{{ row.resourceId ?? '未关联' }}</code></div>
          </template>
          <template #dstIp="{ row }"><code>{{ row.dstIp }}</code></template>
        </DataTable>
        <p class="hint" role="status">已显示 {{ data.length }} 条{{ nextCursor ? '' : '，没有更多记录' }}。</p>
      </template>
    </AsyncStateView>
    <DiagnosticBanner v-if="moreError" :diagnostic="moreError" @retry="load(true)" />
    <button v-else-if="nextCursor" type="button" class="outlined-button small more" :disabled="loading" @click="load(true)">加载更多审计记录</button>
  </section>
</template>
<script setup lang="ts">
import { ref, shallowRef } from 'vue'
import { listAdminDeviceFlows } from '@labweaver/client-sdk'
import type { TailnetFlowRecord } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { extractProblemDetails, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { readCursorPage } from '@/utils/cursorPagination'
import { formatTimestamp } from '@/utils/format'

const columns: DataTableColumn<TailnetFlowRecord>[] = [
  { key: 'at', title: '时间（本地）' },
  { key: 'nodeId', title: '设备 ID / 用户标识' },
  { key: 'srcIp', title: '来源 IP' },
  { key: 'projectId', title: '项目 / 资源 ID' },
  { key: 'dstIp', title: '目标 IP' },
  { key: 'proto', title: '协议' },
  { key: 'dstPort', title: '目标端口', align: 'end' },
]
const flows = ref<AsyncState<TailnetFlowRecord[]>>({ kind: 'idle' })
const moreError = shallowRef<DiagnosticViewModel | null>(null)
const nextCursor = ref<string | null>(null)
const seen = new Set<string>()
const loading = ref(false)
async function load(more = false) {
  if (loading.value) return
  loading.value = true
  moreError.value = null
  if (!more) {
    flows.value = { kind: 'loading', message: '读取全站审计记录…' }
    nextCursor.value = null
    seen.clear()
  }
  try {
    const page = await readCursorPage<TailnetFlowRecord>(
      (cursor) => listAdminDeviceFlows({ query: { limit: 50, ...(cursor ? { cursor } : {}) } }),
      nextCursor.value ?? undefined,
      seen,
    )
    nextCursor.value = page.nextCursor
    if (flows.value.kind === 'success') flows.value.data.push(...page.items)
    else flows.value = page.items.length ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    const status = extractProblemDetails(error)?.status
    // Never echo server details or cursors into the audit view or its copy action.
    if (status === 401 || status === 403) {
      nextCursor.value = null
      seen.clear()
      const message = status === 401 ? '登录已失效，请重新登录后查看全站审计。' : '当前账号无权查看全站审计记录。'
      flows.value = { kind: 'blocked', diagnostic: makeDiagnostic('DEVICE_FLOWS_DENIED', message) }
    } else if (more) {
      moreError.value = makeDiagnostic('DEVICE_FLOWS_MORE_FAILED', '未能加载后续审计记录，已保留当前记录。请重试或刷新列表。', true)
    } else {
      flows.value = { kind: 'error', diagnostic: makeDiagnostic('DEVICE_FLOWS_FAILED', '读取全站审计记录失败，请重试。', true) }
    }
  } finally {
    loading.value = false
  }
}
void load()
</script>
<style scoped>
.flow-panel { display: grid; gap: var(--space-3); grid-template-columns: minmax(0, 1fr); min-inline-size: 0; padding: var(--space-5); }
.flow-header { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-2); }
.flow-header h2 { font: var(--md-sys-title-medium); }
.hint { color: var(--md-sys-color-on-surface-variant); font: var(--md-sys-body-small); }
.flow-table { max-block-size: min(30rem, 65dvh); overflow: auto; white-space: nowrap; margin-block-end: var(--space-2); }
.more { justify-self: start; }
</style>
