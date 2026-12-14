<template>
  <div class="async-state-view">
    <slot v-if="state.kind === 'success'" name="success" :data="state.data" />
    <!-- Shimmer skeleton + status indicator inside the content area. -->
    <div v-else-if="state.kind === 'loading'" class="state-loading" role="status" aria-live="polite" aria-busy="true">
      <div class="state-loading__header">
        <span class="state-spinner" aria-hidden="true" />
        <span class="state-loading__text">{{ state.message ?? loadingText }}</span>
      </div>
      <div v-if="(skeletonRows ?? 4) > 0" class="state-skeleton" aria-hidden="true">
        <span v-for="i in (skeletonRows ?? 4)" :key="i" class="skeleton-bar" :style="{ width: i === (skeletonRows ?? 4) ? '68%' : '100%' }" />
      </div>
    </div>
    <slot v-else-if="state.kind === 'empty'" name="empty">
      <!-- Cloudscape empty state: bold title, optional description and action. -->
      <div class="state-message" role="status">
        <strong class="state-message__title">{{ emptyText }}</strong>
        <span v-if="$slots['empty-description']" class="state-message__description"><slot name="empty-description" /></span>
        <div v-if="$slots['empty-action']" class="state-message__action"><slot name="empty-action" /></div>
      </div>
    </slot>
    <!-- Pass the whole diagnostic so the manual link (helpLink) is kept. -->
    <DiagnosticBanner
      v-else-if="state.kind === 'error' || isFailureState(state.kind)"
      :diagnostic="state.diagnostic"
      :severity="bannerSeverity(state.kind)"
      @retry="$emit('retry')"
    />
  </div>
</template>
<script setup lang="ts" generic="T">
import DiagnosticBanner from './DiagnosticBanner.vue'
import type { AsyncState } from '@/types/async'
interface Props {
  state: AsyncState<T>
  loadingText?: string
  emptyText?: string
  skeletonRows?: number
}
withDefaults(defineProps<Props>(), {
  loadingText: '加载中…',
  emptyText: '暂无数据',
  skeletonRows: 4,
})
defineEmits<{
  retry: []
}>()
type FailureKind = 'error' | 'blocked' | 'timeout' | 'conflict' | 'unauthorized' | 'revoked' | 'sse-gap'
function isFailureState(kind: string): kind is FailureKind {
  return ['error', 'blocked', 'timeout', 'conflict', 'unauthorized', 'revoked', 'sse-gap'].includes(kind)
}
function bannerSeverity(kind: FailureKind): 'error' | 'warning' | 'info' {
  switch (kind) {
    case 'unauthorized':
    case 'revoked':
      return 'warning'
    case 'timeout':
    case 'conflict':
      return 'warning'
    case 'sse-gap':
      return 'info'
    default:
      return 'error'
  }
}
</script>
<style scoped>
.async-state-view { width: 100%; }
.state-message {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: var(--space-1);
  padding: var(--space-8) var(--space-6);
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-medium);
  text-align: center;
}
.state-message__title { color: var(--md-sys-color-on-surface); font: var(--md-sys-title-small); }
.state-message__action { margin-top: var(--space-3); }
.state-loading {
  display: grid;
  gap: var(--space-3);
  padding: var(--space-4);
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-medium);
}
.state-loading__header {
  display: flex;
  align-items: center;
  gap: var(--space-2);
}
.state-skeleton {
  display: grid;
  gap: var(--space-2);
}
.skeleton-bar {
  display: block;
  height: 36px;
  border-radius: var(--md-sys-shape-small);
  background: linear-gradient(
    90deg,
    var(--md-sys-color-surface-container-low) 25%,
    var(--md-sys-color-surface-container) 50%,
    var(--md-sys-color-surface-container-low) 75%
  );
  background-size: 200% 100%;
  animation: state-shimmer 1.4s ease-in-out infinite;
}
@keyframes state-shimmer {
  0% { background-position: 200% 0; }
  100% { background-position: -200% 0; }
}
@media (prefers-reduced-motion: reduce) {
  .skeleton-bar { animation: none; }
}
.state-spinner {
  width: 16px;
  height: 16px;
  border: 2px solid var(--md-sys-color-outline-variant);
  border-top-color: var(--md-sys-color-primary);
  border-radius: 50%;
  animation: state-spin 0.7s linear infinite;
}
@keyframes state-spin {
to { transform: rotate(360deg); }
}
</style>
