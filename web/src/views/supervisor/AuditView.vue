<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>审计</h1>
      <p>全平台的登录事件、管理操作与资源变更，以及终端、VNC、文件等连接事件。记录保留 365 天。</p>
    </header>
    <section class="md-card lw-card">
      <AuditEventsTable :fetch-page="(query) => listAuditEvents({ query })" />
    </section>
  </div>
</template>

<script setup lang="ts">
import { listAuditEvents } from '@labweaver/client-sdk'
import AuditEventsTable from '@/components/supervisor/AuditEventsTable.vue'
</script>
