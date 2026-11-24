<template>
  <section class="csv-results" :aria-label="title" data-testid="csv-results">
    <h3>{{ title }}</h3>
    <p class="lw-hint" data-testid="csv-results-summary">
      共 {{ rows.length }} 行：受理 {{ accepted }} 行，拒绝 {{ rows.length - accepted }} 行。<span v-if="pending">受理的行正在后台处理…</span>
    </p>
    <DataTable :columns="columns" :rows="rows" :aria-label="title">
      <template #row="{ row }">{{ row.row || '—' }}</template>
      <template #username="{ row }"><code class="lw-mono">{{ row.username }}</code></template>
      <template #status="{ row }">
        <span class="lw-badge" :class="{ 'csv-results__rejected': row.status === 'rejected' }">{{ row.status === 'accepted' ? '受理' : '拒绝' }}</span>
      </template>
      <template #outcome="{ row }">
        <span v-if="row.status === 'rejected'" class="csv-results__reason">
          {{ rejectionReason(row) }}
          <code v-if="row.diagnosticCode" class="lw-mono">{{ row.diagnosticCode }}</code>
          <a
            v-if="row.diagnosticCode && DIAGNOSTIC_HELP[row.diagnosticCode]"
            :href="DIAGNOSTIC_HELP[row.diagnosticCode]"
            target="_blank"
            rel="noopener"
            :data-testid="`csv-help-${row.row}`"
          >查看手册说明</a>
        </span>
        <span v-else-if="row.temporaryPassword" class="lw-secret" :data-testid="`csv-password-${row.row}`">
          <span>临时密码</span>
          <code>{{ row.temporaryPassword }}</code>
          <CopyButton :text="row.temporaryPassword" label="复制" />
        </span>
        <span v-else-if="row.delivery">{{ DELIVERY_LABEL[row.delivery as keyof typeof DELIVERY_LABEL] }}</span>
        <span v-else>—</span>
      </template>
    </DataTable>
    <p v-if="rows.some((row) => row.temporaryPassword)" class="lw-hint">
      临时密码只显示这一次，关闭或刷新页面后无法再查看。请现在复制并安全地交给本人；首次登录时必须修改密码。
    </p>
  </section>
</template>

<script setup lang="ts">
import { computed } from 'vue'
import CopyButton from '@/components/common/CopyButton.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import { DIAGNOSTIC_HELP } from '@/types/async'
import { DELIVERY_LABEL, type AccountResultRow } from '@/utils/accounts'

const props = defineProps<{ rows: AccountResultRow[]; title: string; pending?: boolean }>()

const columns: DataTableColumn[] = [
  { key: 'row', title: '行', align: 'end' },
  { key: 'username', title: '用户名' },
  { key: 'status', title: '结果' },
  { key: 'outcome', title: '说明' },
]

const accepted = computed(() => props.rows.filter((row) => row.status === 'accepted').length)

const CODE_REASON: Record<string, string> = {
  invalid_argument: '内容不符合要求',
  conflict: '与已有账号冲突',
  username_taken: '学号或工号已有账号',
  not_found: '找不到对应的账号或组织',
}

function rejectionReason(row: AccountResultRow): string {
  const reason = (row.diagnosticCode && CODE_REASON[row.diagnosticCode]) || '被拒绝'
  return row.detail ? `${reason}：${row.detail}` : reason
}
</script>

<style scoped>
.csv-results {
  display: grid;
  gap: var(--space-2);
}

.csv-results h3 {
  font: var(--md-sys-title-small);
}

.csv-results__rejected {
  background: var(--md-sys-color-error-container, var(--md-sys-color-surface-container));
  color: var(--md-sys-color-error);
}

.csv-results__reason {
  display: inline-flex;
  flex-wrap: wrap;
  gap: var(--space-2);
}
</style>
