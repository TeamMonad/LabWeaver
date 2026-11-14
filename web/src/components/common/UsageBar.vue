<template>
  <div class="usage-bar">
    <div class="usage-bar__label">
      <span>{{ label }}</span>
      <span class="usage-bar__value">
        {{ usage.requested === null ? '已请求 不可用' : `已请求 ${format(usage.requested)}` }}
        / 可分配 {{ usage.allocatable === null ? '不可用' : format(usage.allocatable) }}
      </span>
    </div>
    <div
      class="usage-bar__track"
      role="meter"
      :aria-label="`${label} 占用`"
      aria-valuemin="0"
      aria-valuemax="100"
      :aria-valuenow="usage.fraction === null ? undefined : Math.round(usage.fraction * 100)"
      :aria-valuetext="usage.fraction === null ? '不可用' : `${Math.round(usage.fraction * 100)}%`"
    >
      <span v-if="usage.fraction !== null" class="usage-bar__fill" :style="{ width: `${usage.fraction * 100}%` }" />
    </div>
  </div>
</template>

<script setup lang="ts">
import type { UsageView } from '@/utils/nodes'

defineProps<{ label: string; usage: UsageView; format: (value: number) => string }>()
</script>

<style scoped>
.usage-bar {
  display: grid;
  gap: var(--space-1);
  font: var(--md-sys-body-small);
}

.usage-bar__label {
  display: flex;
  justify-content: space-between;
  gap: var(--space-2);
}

.usage-bar__value {
  color: var(--md-sys-color-on-surface-variant);
}

.usage-bar__track {
  height: 6px;
  overflow: hidden;
  border-radius: var(--md-sys-shape-full);
  background: var(--md-sys-color-surface-container-highest);
}

.usage-bar__fill {
  display: block;
  height: 100%;
  background: var(--md-sys-color-primary);
}
</style>
