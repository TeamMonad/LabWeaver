<template>
  <div class="operation-status" role="status" data-testid="operation-status">
    <template v-if="state.kind === 'following'">
      <span class="spinner" aria-hidden="true" />
      <span>{{ label }}进行中：{{ state.snapshot ? OPERATION_STATUS_LABEL[state.snapshot.status] ?? state.snapshot.status : '已受理' }}</span>
    </template>
    <span v-else-if="state.kind === 'done'" :class="{ failed: !state.snapshot.succeeded }">
      {{ label }}{{ state.snapshot.succeeded ? '已完成' : `未完成：${OPERATION_STATUS_LABEL[state.snapshot.status] ?? state.snapshot.status}` }}
    </span>
    <DiagnosticBanner v-else-if="state.kind === 'error'" :diagnostic="{ ...state.diagnostic, retryable: true }" @retry="$emit('retry')" />
  </div>
</template>

<script setup lang="ts">
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import type { FollowState } from '@/composables/useOperationFollower'

defineProps<{ state: FollowState; label: string }>()
defineEmits<{ retry: [] }>()

const OPERATION_STATUS_LABEL: Record<string, string> = {
  accepted: '已受理',
  running: '处理中',
  succeeded: '成功',
  failed: '失败',
  cancelled: '已取消',
  creating: '创建中',
  ready: '就绪',
  deleting: '删除中',
  deleted: '已删除',
}
</script>

<style scoped>
.operation-status {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}

.failed {
  color: var(--md-sys-color-error);
}

.spinner {
  width: 14px;
  height: 14px;
  border: 2px solid var(--md-sys-color-outline-variant);
  border-top-color: var(--md-sys-color-primary);
  border-radius: 50%;
  animation: operation-spin 0.8s linear infinite;
}

@keyframes operation-spin {
  to { transform: rotate(360deg); }
}
</style>
