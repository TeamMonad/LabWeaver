<template>
  <span class="vm-quota-reason" data-testid="vm-quota-reason">
    <span data-testid="vm-quota-summary">{{ vmQuotaSummary(message) }}{{ canOperate(role) ? `：${VM_QUOTA_HINT}` : '。' }}</span>
    <details v-if="role === 'platform_admin' && message" class="raw" data-testid="vm-quota-raw">
      <summary>诊断信息</summary>
      <code>{{ message }}</code>
    </details>
  </span>
</template>

<script setup lang="ts">
import type { EffectiveProjectRole } from '@labweaver/client-sdk'
import { canOperate } from '@/utils/projectAccess'
import { vmQuotaSummary, VM_QUOTA_HINT } from '@/utils/vms'

/**
 * Why a VM waits for the project quota: which quota is short, what an operating
 * member can do, and the platform's raw KubeVirt text for platform admins only.
 */
defineProps<{
  message: string | null | undefined
  role: EffectiveProjectRole | null
}>()
</script>

<style scoped>
.vm-quota-reason {
  display: grid;
  gap: var(--space-1);
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}

.raw code {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
</style>
