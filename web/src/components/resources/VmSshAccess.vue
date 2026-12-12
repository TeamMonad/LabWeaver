<template>
  <div class="ssh-access">
    <p v-if="access.user">SSH 登录用户：<code>{{ access.user }}</code>（镜像声明）</p>
    <p v-else>SSH 登录用户未声明。请查镜像说明或向管理员确认系统内的默认用户，不要用平台账号名代替。</p>
    <p v-if="access.mode === 'guest-agent'" class="hint">Guest Agent 只同步项目 owner 和 editor 登记的账号公钥。公钥增删和成员变更须等项目与 VM 均同步成功才生效，不保证实时撤销。</p>
    <p v-else-if="access.mode === 'cloud-init'" class="hint">cloud-init（NoCloud）只在创建时取项目 owner 和 editor 已同步的账号公钥及额外指定的公钥，首次启动时写入。此后增删公钥或移除成员不会自动更新已有 VM，旧公钥可能仍有效，请在机内手动更新并核实。</p>
    <p v-else class="hint">这台 VM 没有记录公钥写入方式。请在机内核实已有公钥，不要依赖账号变更自动撤销。</p>
  </div>
</template>
<script setup lang="ts">
import type { VmSshAccess } from '@/utils/vms'
defineProps<{ access: VmSshAccess }>()
</script>
<style scoped>
.ssh-access { display: grid; gap: var(--space-1); overflow-wrap: anywhere; font: var(--md-sys-body-medium); }
.hint { font: var(--md-sys-body-small); color: var(--md-sys-color-on-surface-variant); }
</style>
