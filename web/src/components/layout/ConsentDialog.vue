<template>
  <AlertDialogRoot :open="required">
    <AlertDialogPortal v-if="required">
      <AlertDialogOverlay class="consent-dialog__scrim" />
      <AlertDialogContent class="consent-dialog" data-testid="consent-dialog" @escape-key-down.prevent>
        <AlertDialogTitle as="h2" class="consent-dialog__title">使用规范与个人信息说明</AlertDialogTitle>
        <AlertDialogDescription as="p" class="consent-dialog__lead">
          请阅读以下最新版本。同意后页面会继续加载；此前未执行的提交不会自动重发。
        </AlertDialogDescription>
        <div v-if="policies.kind === 'loading'" class="consent-dialog__status" role="status">正在读取…</div>
        <DiagnosticBanner v-else-if="policies.kind === 'error'" :diagnostic="policies.diagnostic" @retry="loadPolicies" />
        <div v-else-if="policies.kind === 'success'" class="consent-dialog__documents">
          <section v-for="document in documents" :key="document.kind" class="consent-dialog__document" :aria-label="KIND_LABEL[document.kind]">
            <h3>{{ KIND_LABEL[document.kind] }}<span class="consent-dialog__version">第 {{ document.version }} 版 · {{ formatTimestamp(document.publishedAt) }} 发布</span></h3>
            <div class="consent-dialog__body" tabindex="0">{{ document.body }}</div>
          </section>
        </div>
        <p v-if="changed" class="consent-dialog__status" role="status">协议版本已更新，请重新阅读后再同意。</p>
        <p v-if="auth.error.value" class="lw-form-error" role="alert">{{ auth.error.value.message }}</p>
        <div class="consent-dialog__actions">
          <button type="button" class="text-button" :disabled="accepting || auth.isLoading.value" @click="auth.logout()">退出登录</button>
          <button
            type="button"
            class="filled-button"
            :disabled="policies.kind !== 'success' || accepting || auth.isLoading.value"
            data-testid="consent-accept"
            @click="accept"
          >
            {{ accepting ? '正在提交…' : '同意并继续' }}
          </button>
        </div>
      </AlertDialogContent>
    </AlertDialogPortal>
  </AlertDialogRoot>
</template>
<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import {
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogOverlay,
  AlertDialogPortal,
  AlertDialogRoot,
  AlertDialogTitle,
} from 'reka-ui'
import { acceptPolicies, getCurrentPolicies } from '@labweaver/client-sdk'
import type { CurrentPolicies, PolicyDocument, PolicyKind } from '@labweaver/client-sdk'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { reportConsentRequired, useConsentPrompt } from '@/api/consent'
import { useAuth } from '@/composables/useAuth'
import { useMe } from '@/composables/useAccount'
import { diagnosticFromError, makeDiagnostic, type AsyncState } from '@/types/async'
import { formatTimestamp, idempotencyKey } from '@/utils/format'
const KIND_LABEL: Record<PolicyKind, string> = { terms: '使用规范', privacy: '个人信息说明' }
const auth = useAuth()
const { me, load: loadMe, applyConsent } = useMe()
const { required, active, accepted } = useConsentPrompt()
const policies = ref<AsyncState<CurrentPolicies>>({ kind: 'idle' })
const accepting = ref(false)
const changed = ref(false)
const documents = computed<PolicyDocument[]>(() => {
  if (policies.value.kind !== 'success') return []
  const { terms, privacy } = policies.value.data
  return [terms, privacy].filter((document): document is PolicyDocument => Boolean(document))
})
async function loadPolicies() {
  if (!active() || policies.value.kind === 'loading') return
  policies.value = { kind: 'loading' }
  const result = await getCurrentPolicies()
  if (!active()) return
  if (result.error) {
    policies.value = { kind: 'error', diagnostic: { ...diagnosticFromError(result.error, 'POLICIES_LOAD_FAILED', '读取使用规范失败。'), retryable: true } }
    return
  }
  const { consent, terms, privacy } = result.data
  if (consent.accepted) {
    applyConsent(consent)
    accepted()
    return
  }
  if ((!terms && !privacy) || (terms?.version ?? null) !== (consent.terms ?? null) || (privacy?.version ?? null) !== (consent.privacy ?? null)) {
    policies.value = { kind: 'error', diagnostic: makeDiagnostic('POLICIES_CHANGED', '协议版本发生变化，请重新获取最新内容。', true) }
    return
  }
  policies.value = { kind: 'success', data: result.data }
}
async function accept() {
  if (accepting.value || auth.isLoading.value || !active() || !required.value || policies.value.kind !== 'success') return
  accepting.value = true
  changed.value = false
  try {
    const { terms, privacy } = policies.value.data
    const result = await acceptPolicies({
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { terms: terms?.version ?? null, privacy: privacy?.version ?? null },
    })
    if (!active()) return
    if (result.error) {
      const diagnostic = diagnosticFromError(result.error, 'POLICIES_ACCEPT_FAILED', '未能确认协议提交结果。')
      if (diagnostic.status !== 409) {
        // A lost response may already have committed. Retry reads the status,
        // never submits consent again without an explicit new user decision.
        policies.value = { kind: 'error', diagnostic: { ...diagnostic, retryable: true, nextStep: '点击“重试”重新读取协议和同意状态，不会重复提交。' } }
        return
      }
    } else if (result.data.accepted) {
      applyConsent(result.data)
      accepted()
      return
    }
    changed.value = true
    await loadPolicies()
  } finally {
    accepting.value = false
  }
}
watch(required, open => {
  changed.value = false
  if (open) void loadPolicies()
  else policies.value = { kind: 'idle' }
})
watch(me, state => {
  if (active() && state.kind === 'success' && !state.data.consent.accepted) reportConsentRequired()
}, { immediate: true })
void loadMe()
</script>
<style scoped>
.consent-dialog__scrim {
  position: fixed;
  inset: 0;
  z-index: 2100;
  background: var(--md-sys-color-scrim);
}
.consent-dialog {
  position: fixed;
  top: 50%;
  left: 50%;
  z-index: 2101;
  display: grid;
  gap: var(--space-3);
  width: min(720px, calc(100vw - 32px));
  max-height: calc(100vh - 48px);
  padding: var(--space-6);
  overflow-y: auto;
  overscroll-behavior: contain;
  grid-template-rows: auto auto minmax(min-content, 1fr);
  border-radius: var(--md-sys-shape-extra-large);
  background: var(--md-sys-color-surface-container-high);
  color: var(--md-sys-color-on-surface);
  transform: translate(-50%, -50%);
}
.consent-dialog__title { font: var(--md-sys-headline-small); }
.consent-dialog__lead, .consent-dialog__status, .consent-dialog__version {
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-medium);
}
.consent-dialog__documents {
  display: grid;
  gap: var(--space-4);
  min-height: 0;
  overflow-y: auto;
}
.consent-dialog__document h3 {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: var(--space-2);
  margin-bottom: var(--space-2);
  font: var(--md-sys-title-medium);
}
.consent-dialog__version { font: var(--md-sys-body-small); }
.consent-dialog__body {
  max-height: 40vh;
  padding: var(--space-3);
  overflow-y: auto;
  border: 1px solid var(--md-sys-color-outline-variant);
  border-radius: var(--md-sys-shape-small);
  background: var(--md-sys-color-surface);
  font: var(--md-sys-body-medium);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
.consent-dialog__actions { display: flex; flex-wrap: wrap; justify-content: flex-end; gap: var(--space-2); }
</style>
