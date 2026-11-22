<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>访问令牌</h1>
      <p>个人访问令牌让脚本和命令行以你的身份调用平台接口（请求头 <code>Authorization: Bearer lwpat_…</code>）。令牌只在创建后显示一次，最长有效 90 天。</p>
    </header>

    <section
      v-if="secret"
      class="md-card lw-card token-secret"
      role="alert"
      aria-labelledby="token-secret-title"
      data-testid="token-secret"
    >
      <h2 id="token-secret-title">新的访问令牌</h2>
      <p class="lw-secret">
        <code data-testid="token-secret-value">{{ secret.token }}</code>
        <CopyButton :text="secret.token" label="复制令牌" />
      </p>
      <p class="lw-hint">令牌只显示这一次：关闭提示或刷新页面后无法再查看。请立即复制并妥善保存，不要发给他人或写进代码仓库。</p>
      <div class="lw-actions">
        <button type="button" class="tonal-button small" @click="secret = null">我已保存，关闭</button>
      </div>
    </section>
    <DiagnosticBanner v-if="completionFailure" :diagnostic="completionFailure" data-testid="token-completion-failure" />

    <section class="md-card lw-card" aria-labelledby="token-create-title">
      <h2 id="token-create-title">创建令牌</h2>
      <form class="lw-form-row" @submit.prevent="create">
        <label class="lw-field lw-field--wide">
          <span class="lw-field-label">名称</span>
          <input v-model.trim="name" class="text-input" maxlength="120" placeholder="例如：实验室工作站" data-testid="token-name" />
        </label>
        <label class="lw-field">
          <span class="lw-field-label">有效期（天，1–{{ PERSONAL_TOKEN_MAX_DAYS }}）</span>
          <input v-model.number="days" class="text-input" type="number" min="1" :max="PERSONAL_TOKEN_MAX_DAYS" step="1" data-testid="token-days" />
        </label>
        <button type="submit" class="filled-button" :disabled="creating" data-testid="token-create">创建令牌</button>
      </form>
      <p v-if="formError" class="lw-form-error" role="alert">{{ formError }}</p>
      <p class="lw-hint">点击后浏览器跳转到登录系统确认授权，完成后回到本页显示令牌。</p>
      <DiagnosticBanner v-if="createFailure" :diagnostic="createFailure" />
    </section>

    <section class="md-card lw-card" aria-labelledby="token-list-title">
      <h2 id="token-list-title">我的令牌</h2>
      <AsyncStateView :state="tokens" empty-text="还没有访问令牌。" @retry="load">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="data" aria-label="访问令牌">
            <template #status="{ row }"><span class="lw-badge">{{ STATUS_LABEL[row.status as PersonalTokenStatus] ?? row.status }}</span></template>
            <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
            <template #expiresAt="{ row }">{{ formatTimestamp(row.expiresAt) }}</template>
            <template #lastUsedAt="{ row }">{{ row.lastUsedAt ? formatTimestamp(row.lastUsedAt) : '从未使用' }}</template>
            <template #actions="{ row }">
              <button
                v-if="row.status === 'active'"
                type="button"
                class="text-button small error"
                :data-testid="`token-revoke-${row.id}`"
                @click="pendingRevoke = row"
              >
                撤销
              </button>
              <span v-else-if="row.revokedAt" class="lw-hint">{{ formatTimestamp(row.revokedAt) }} 撤销</span>
            </template>
          </DataTable>
        </template>
      </AsyncStateView>
      <DiagnosticBanner v-if="revokeFailure" :diagnostic="revokeFailure" />
    </section>

    <ConfirmDialog
      :open="Boolean(pendingRevoke)"
      title="撤销令牌？"
      :description="`撤销后「${pendingRevoke?.name ?? ''}」立即失效，使用它的脚本和命令行会收到 401。撤销不可恢复。`"
      confirm-text="撤销"
      severity="error"
      @confirm="revoke"
      @cancel="pendingRevoke = null"
    />
  </div>
</template>

<script setup lang="ts">
import { onMounted, ref, shallowRef } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import CopyButton from '@/components/common/CopyButton.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { createPersonalToken, listPersonalTokens, revealPersonalToken, revokePersonalToken } from '@labweaver/client-sdk'
import type { PersonalToken, PersonalTokenSecret, PersonalTokenStatus } from '@labweaver/client-sdk'
import { diagnosticFromError, makeDiagnostic, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { formatTimestamp } from '@/utils/format'
import { navigateTopLevel } from '@/utils/navigation'

const STATUS_LABEL: Record<PersonalTokenStatus, string> = { active: '有效', expired: '已过期', revoked: '已撤销' }
/** The gateway's upper bound for `expiresInDays`. */
const PERSONAL_TOKEN_MAX_DAYS = 90

const columns: DataTableColumn[] = [
  { key: 'name', title: '名称' },
  { key: 'status', title: '状态' },
  { key: 'createdAt', title: '创建时间' },
  { key: 'expiresAt', title: '到期时间' },
  { key: 'lastUsedAt', title: '最近使用' },
  { key: 'actions', title: '操作' },
]

const route = useRoute()
const router = useRouter()
const tokens = ref<AsyncState<PersonalToken[]>>({ kind: 'idle' })
const name = ref('')
const days = ref(30)
const formError = ref('')
const creating = ref(false)
const createFailure = ref<DiagnosticViewModel | null>(null)
const secret = ref<PersonalTokenSecret | null>(null)
const completionFailure = ref<DiagnosticViewModel | null>(null)
const pendingRevoke = shallowRef<PersonalToken | null>(null)
const revokeFailure = ref<DiagnosticViewModel | null>(null)

/** Gateway diagnostics answer with the bare code as detail; give the token-specific reason instead. */
function tokenFailure(error: unknown, fallbackCode: string, fallbackMessage: string): DiagnosticViewModel {
  const diagnostic = diagnosticFromError(error, fallbackCode, fallbackMessage)
  switch (diagnostic.code) {
    case 'quota_exceeded':
      return { ...diagnostic, message: '有效令牌已达上限（50 个）。', nextStep: '请先撤销不再使用的令牌，再创建新令牌。' }
    case 'not_found':
      return { ...diagnostic, message: '令牌已经显示过，或创建已超过 10 分钟，无法再次显示。', nextStep: '请撤销这个令牌，再重新创建一个。' }
    case 'forbidden':
      return { ...diagnostic, message: '只能在浏览器登录会话中创建和查看令牌。' }
    default:
      return diagnostic
  }
}

async function load() {
  tokens.value = { kind: 'loading', message: '加载令牌…' }
  const result = await listPersonalTokens()
  if (result.error) {
    tokens.value = { kind: 'error', diagnostic: tokenFailure(result.error, 'TOKENS_LOAD_FAILED', '加载令牌失败。') }
    return
  }
  tokens.value = result.data.items.length ? { kind: 'success', data: result.data.items } : { kind: 'empty' }
}

async function create() {
  formError.value = ''
  createFailure.value = null
  if (!name.value) formError.value = '请填写令牌名称。'
  else if (!Number.isInteger(days.value) || days.value < 1 || days.value > PERSONAL_TOKEN_MAX_DAYS) formError.value = `有效期须为 1–${PERSONAL_TOKEN_MAX_DAYS} 天的整数。`
  if (formError.value) return
  creating.value = true
  try {
    const result = await createPersonalToken({ headers: {}, body: { name: name.value, expiresInDays: days.value } })
    if (result.error) {
      createFailure.value = tokenFailure(result.error, 'TOKEN_CREATE_FAILED', '创建令牌失败。')
      return
    }
    navigateTopLevel(result.data.authorizationUrl)
  } finally {
    creating.value = false
  }
}

/** The gateway returns here after the grant; the secret is fetched exactly once. */
async function completeCreation() {
  const created = typeof route.query.created === 'string' ? route.query.created : null
  const failed = typeof route.query.error === 'string' ? route.query.error : null
  if (!created && !failed) return
  // Leave the address first, so a reload or remount never asks for the secret again.
  await router.replace({ path: route.path, query: {} })
  if (failed) {
    completionFailure.value = failed === 'forbidden'
      ? makeDiagnostic(failed, '登录系统没有授权创建令牌（可能点击了拒绝）。', false)
      : makeDiagnostic(failed, '创建令牌没有完成，令牌未生成。', false)
    if (!completionFailure.value.nextStep) completionFailure.value.nextStep = '请重新创建令牌。'
    return
  }
  const result = await revealPersonalToken({ headers: {}, path: { tokenId: created as string } })
  if (result.error) {
    completionFailure.value = tokenFailure(result.error, 'TOKEN_REVEAL_FAILED', '读取新令牌失败。')
    return
  }
  secret.value = result.data
}

async function revoke() {
  const token = pendingRevoke.value
  pendingRevoke.value = null
  if (!token) return
  revokeFailure.value = null
  const result = await revokePersonalToken({ headers: {}, path: { tokenId: token.id } })
  if (result.error) {
    revokeFailure.value = tokenFailure(result.error, 'TOKEN_REVOKE_FAILED', '撤销令牌失败。')
    return
  }
  await load()
}

onMounted(async () => {
  await completeCreation()
  await load()
})
</script>

<style scoped>
.token-secret {
  border: 1px solid var(--md-sys-color-primary);
}
</style>
