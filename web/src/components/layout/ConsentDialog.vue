<template>
  <AlertDialogRoot :open="consentRequired">
    <AlertDialogPortal>
      <AlertDialogOverlay class="consent-dialog__scrim" />
      <AlertDialogContent class="consent-dialog" data-testid="consent-dialog" @escape-key-down.prevent>
        <AlertDialogTitle as="h2" class="consent-dialog__title">使用规范与个人信息说明</AlertDialogTitle>
        <AlertDialogDescription as="p" class="consent-dialog__lead">
          继续使用平台前，请阅读并同意以下最新版本。未同意前平台不会执行任何操作。
        </AlertDialogDescription>

        <div v-if="policies.kind === 'loading'" class="consent-dialog__status" role="status">正在读取…</div>
        <DiagnosticBanner v-else-if="policies.kind === 'error'" :diagnostic="policies.diagnostic" @retry="loadPolicies" />
        <div v-else-if="policies.kind === 'success'" class="consent-dialog__documents">
          <section v-for="document in documents" :key="document.kind" class="consent-dialog__document" :aria-label="KIND_LABEL[document.kind]">
            <h3>{{ KIND_LABEL[document.kind] }}<span class="consent-dialog__version">第 {{ document.version }} 版 · {{ formatTimestamp(document.publishedAt) }} 发布</span></h3>
            <div class="consent-dialog__body" tabindex="0">{{ document.body }}</div>
          </section>
        </div>

        <DiagnosticBanner v-if="acceptError" :diagnostic="acceptError" />
        <div class="consent-dialog__actions">
          <button type="button" class="text-button" :disabled="accepting" @click="auth.logout()">退出登录</button>
          <button
            type="button"
            class="filled-button"
            :disabled="policies.kind !== 'success' || accepting"
            data-testid="consent-accept"
            @click="accept"
          >
            同意并继续
          </button>
        </div>
      </AlertDialogContent>
    </AlertDialogPortal>
  </AlertDialogRoot>
</template>

<script setup lang="ts">
/**
 * Blocks the portal until the signed-in user accepts the current terms and
 * privacy notice. Opened on first login (`/api/v1/me` reports no consent) and
 * whenever a request is refused with 403 `consent_required`; it has no close
 * control: the only ways out are accepting or signing out.
 */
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
import { consentRequired, reportConsentRequired } from '@/api/consent'
import { sessionEpoch } from '@/api/session'
import { useAuth } from '@/composables/useAuth'
import { useMe } from '@/composables/useAccount'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { formatTimestamp, idempotencyKey } from '@/utils/format'

const KIND_LABEL: Record<PolicyKind, string> = { terms: '使用规范', privacy: '个人信息说明' }

const auth = useAuth()
const { me, load: loadMe } = useMe()
const policies = ref<AsyncState<CurrentPolicies>>({ kind: 'idle' })
const accepting = ref(false)
const acceptError = ref<DiagnosticViewModel | null>(null)

const documents = computed<PolicyDocument[]>(() => {
  if (policies.value.kind !== 'success') return []
  const { terms, privacy } = policies.value.data
  return [terms, privacy].filter((document): document is PolicyDocument => Boolean(document))
})

async function loadPolicies() {
  policies.value = { kind: 'loading' }
  const result = await getCurrentPolicies()
  if (result.error) {
    policies.value = { kind: 'error', diagnostic: { ...diagnosticFromError(result.error, 'POLICIES_LOAD_FAILED', '读取使用规范失败。'), retryable: true } }
    return
  }
  // Accepted meanwhile (another tab) or nothing published: nothing to ask.
  if (result.data.consent.accepted) consentRequired.value = false
  else policies.value = { kind: 'success', data: result.data }
}

async function accept() {
  if (policies.value.kind !== 'success') return
  accepting.value = true
  acceptError.value = null
  try {
    const { terms, privacy } = policies.value.data
    const result = await acceptPolicies({
      headers: { 'Idempotency-Key': idempotencyKey() },
      body: { terms: terms?.version ?? null, privacy: privacy?.version ?? null },
    })
    if (result.error) {
      acceptError.value = diagnosticFromError(result.error, 'POLICIES_ACCEPT_FAILED', '提交同意失败。')
      return
    }
    if (result.data.accepted) {
      consentRequired.value = false
      void loadMe(true)
    } else {
      // A newer version was published while reading: show it.
      await loadPolicies()
    }
  } finally {
    accepting.value = false
  }
}

// First login: the profile tells whether the current versions were accepted.
watch(
  () => [auth.isAuthenticated.value, sessionEpoch.value] as const,
  async ([signedIn]) => {
    if (!signedIn) {
      consentRequired.value = false
      return
    }
    await loadMe()
    if (me.value.kind === 'success' && !me.value.data.consent.accepted) reportConsentRequired()
  },
  { immediate: true },
)

watch(consentRequired, (open) => {
  acceptError.value = null
  if (open) void loadPolicies()
  else policies.value = { kind: 'idle' }
}, { immediate: true })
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
  overflow: hidden;
  grid-template-rows: auto auto minmax(0, 1fr) auto auto;
  border-radius: var(--md-sys-shape-extra-large);
  background: var(--md-sys-color-surface-container-high);
  color: var(--md-sys-color-on-surface);
  transform: translate(-50%, -50%);
}

.consent-dialog__title {
  font: var(--md-sys-headline-small);
}

.consent-dialog__lead,
.consent-dialog__status,
.consent-dialog__version {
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

.consent-dialog__version {
  font: var(--md-sys-body-small);
}

.consent-dialog__body {
  max-height: 40vh;
  padding: var(--space-3);
  overflow-y: auto;
  border: 1px solid var(--md-sys-color-outline-variant);
  border-radius: var(--md-sys-shape-small);
  background: var(--md-sys-color-surface);
  font: var(--md-sys-body-medium);
  white-space: pre-wrap;
}

.consent-dialog__actions {
  display: flex;
  justify-content: flex-end;
  gap: var(--space-2);
}
</style>
