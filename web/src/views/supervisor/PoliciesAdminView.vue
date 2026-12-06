<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>使用规范</h1>
      <p>发布使用规范和个人信息说明的新版本。发布后所有用户在下一次操作时须重新阅读并同意（平台缓存最长 60 秒）；已发布的版本不能修改。</p>
    </header>

    <section class="md-card lw-card" aria-labelledby="policy-publish-title">
      <h2 id="policy-publish-title">发布新版本</h2>
      <form class="lw-form" @submit.prevent="confirmPublish = true">
        <label class="lw-field">
          <span class="lw-field-label">类型</span>
          <AppSelect v-model="kind" aria-label="类型">
            <option value="terms">使用规范</option>
            <option value="privacy">个人信息说明</option>
          </AppSelect>
        </label>
        <label class="lw-field">
          <span class="lw-field-label">全文</span>
          <textarea v-model="body" class="text-input" rows="12" maxlength="100000" data-testid="policy-body" />
        </label>
        <div class="lw-actions">
          <button type="submit" class="filled-button" :disabled="!body.trim() || publishing" data-testid="policy-publish">发布新版本</button>
          <button v-if="latest(kind)" type="button" class="text-button small" @click="body = latest(kind)?.body ?? ''">以当前版本为底稿</button>
        </div>
        <DiagnosticBanner v-if="outcome" :diagnostic="outcome.diagnostic" :severity="outcome.kind === 'success' ? 'info' : 'error'" />
      </form>
    </section>

    <section class="md-card lw-card" aria-labelledby="policy-list-title">
      <h2 id="policy-list-title">已发布的版本</h2>
      <AsyncStateView :state="policies" empty-text="还没有发布任何版本。用户不需要同意。" @retry="load">
        <template #success="{ data }">
          <details v-for="policy in data" :key="`${policy.kind}:${policy.version}`" class="policy-version">
            <summary>
              <strong>{{ KIND_LABEL[policy.kind] }} 第 {{ policy.version }} 版</strong>
              <span v-if="latest(policy.kind)?.version === policy.version" class="lw-badge">当前</span>
              <span class="lw-hint">{{ formatTimestamp(policy.publishedAt) }} 由 <code class="lw-mono">{{ policy.publishedBy }}</code> 发布</span>
            </summary>
            <div class="lw-pre policy-version__body">{{ policy.body }}</div>
          </details>
        </template>
      </AsyncStateView>
    </section>

    <ConfirmDialog
      :open="confirmPublish"
      :title="`发布新版${KIND_LABEL[kind]}？`"
      description="发布后不能修改或撤回。所有用户在下一次操作时须重新同意，未同意前平台拒绝他们的请求。"
      confirm-text="发布"
      @confirm="publish"
      @cancel="confirmPublish = false"
    />
  </div>
</template>

<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { listPolicies, publishPolicy } from '@labweaver/client-sdk'
import type { PolicyDocument, PolicyKind } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import AppSelect from '@/components/form/AppSelect.vue'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { formatTimestamp, idempotencyKey } from '@/utils/format'

const KIND_LABEL: Record<PolicyKind, string> = { terms: '使用规范', privacy: '个人信息说明' }

const policies = ref<AsyncState<PolicyDocument[]>>({ kind: 'idle' })
const kind = ref<PolicyKind>('terms')
const body = ref('')
const publishing = ref(false)
const confirmPublish = ref(false)
const outcome = ref<{ kind: 'success' | 'error'; diagnostic: DiagnosticViewModel } | null>(null)

function latest(policyKind: PolicyKind): PolicyDocument | undefined {
  if (policies.value.kind !== 'success') return undefined
  return policies.value.data.filter((policy) => policy.kind === policyKind).sort((a, b) => b.version - a.version)[0]
}

async function load() {
  policies.value = { kind: 'loading' }
  const result = await listPolicies()
  if (result.error) {
    policies.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'POLICIES_LOAD_FAILED', '加载使用规范失败。') }
    return
  }
  const sorted = [...result.data].sort((a, b) => (a.kind === b.kind ? b.version - a.version : a.kind.localeCompare(b.kind)))
  policies.value = sorted.length ? { kind: 'success', data: sorted } : { kind: 'empty' }
}

async function publish() {
  confirmPublish.value = false
  publishing.value = true
  outcome.value = null
  try {
    const result = await publishPolicy({ headers: { 'Idempotency-Key': idempotencyKey() }, body: { kind: kind.value, body: body.value } })
    if (result.error) {
      outcome.value = { kind: 'error', diagnostic: adminFailure(result.error, 'POLICY_PUBLISH_FAILED', '发布失败。').diagnostic }
      return
    }
    outcome.value = { kind: 'success', diagnostic: makeDiagnostic('POLICY_PUBLISHED', `${KIND_LABEL[result.data.kind]}第 ${result.data.version} 版已发布。`) }
    body.value = ''
    await load()
  } finally {
    publishing.value = false
  }
}

onMounted(load)
</script>

<style scoped>
.policy-version {
  padding: var(--space-2) 0;
  border-bottom: 1px solid var(--md-sys-color-outline-variant);
}

.policy-version summary {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: var(--space-2);
  cursor: pointer;
}

.policy-version__body {
  max-height: 360px;
  margin-top: var(--space-2);
  padding: var(--space-3);
  overflow-y: auto;
  border-radius: var(--md-sys-shape-small);
  background: var(--md-sys-color-surface-container-low);
  font: var(--md-sys-body-medium);
}
</style>
