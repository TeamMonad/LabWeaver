<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>SSH 公钥</h1>
      <p>登记的公钥属于你的账号。只接受 ed25519、ECDSA P-256/P-384 和不少于 3072 位的 RSA。</p>
      <p>VM 使用 cloud-init（NoCloud）时，只在创建时取一次公钥，之后增删不会更新已有 VM。使用 Guest Agent 的 VM 要等项目和虚拟机同步成功，删除公钥不保证立即失效。</p>
    </header>
    <section class="md-card lw-card" aria-labelledby="ssh-add-title">
      <h2 id="ssh-add-title">添加公钥</h2>
      <form class="lw-form" @submit.prevent="add">
        <div class="lw-field">
          <label for="ssh-public-key" class="lw-field-label">OpenSSH 公钥（一行）</label>
          <span id="ssh-key-privacy">只填写 <code>.pub</code> 文件的内容，例如 <code>~/.ssh/id_ed25519.pub</code>。私钥必须留在本机，切勿上传或粘贴。</span>
          <span class="keygen-hint">还没有密钥？在本机终端运行：<code class="lw-mono">ssh-keygen -t ed25519</code><CopyButton text="ssh-keygen -t ed25519" label="复制生成命令" aria-label="复制生成 SSH 密钥命令" /></span>
          <textarea
            id="ssh-public-key"
            v-model="publicKey"
            class="text-input lw-mono"
            rows="3"
            maxlength="16384"
            name="publicKey"
            :aria-describedby="inputError ? 'ssh-key-privacy ssh-key-error' : 'ssh-key-privacy'"
            autocapitalize="none"
            autocorrect="off"
            spellcheck="false"
            placeholder="ssh-ed25519 AAAA… user@host"
            :aria-invalid="Boolean(inputError || addFailure)"
            data-testid="ssh-key-input"
          />
        </div>
        <p v-if="inputError" id="ssh-key-error" class="lw-form-error" role="alert" data-testid="ssh-key-error">{{ inputError }}</p>
        <DiagnosticBanner v-if="addFailure" :diagnostic="addFailure" data-testid="ssh-key-failure" />
        <div class="lw-actions">
          <button type="submit" class="filled-button" :disabled="adding" data-testid="ssh-key-add">添加</button>
        </div>
      </form>
    </section>
    <section class="md-card lw-card" aria-labelledby="ssh-list-title">
      <h2 id="ssh-list-title">已登记的公钥</h2>
      <AsyncStateView :state="keys" empty-text="还没有登记公钥。" @retry="load">
        <template #success="{ data }">
          <DataTable :columns="columns" :rows="data" aria-label="SSH 公钥">
            <template #algorithm="{ row }"><code class="lw-mono">{{ row.algorithm }}</code></template>
            <template #fingerprint="{ row }"><code class="lw-mono">{{ row.fingerprint }}</code></template>
            <template #comment="{ row }">{{ row.comment || '—' }}</template>
            <template #createdAt="{ row }">{{ formatTimestamp(row.createdAt) }}</template>
            <template #actions="{ row }">
              <button type="button" class="text-button small error" :data-testid="`ssh-key-delete-${row.id}`" @click="pendingDelete = row">删除</button>
            </template>
          </DataTable>
        </template>
      </AsyncStateView>
      <DiagnosticBanner v-if="deleteFailure" :diagnostic="deleteFailure" />
    </section>
    <ConfirmDialog
      :open="Boolean(pendingDelete)"
      title="删除公钥？"
      :description="`从账号删除指纹为 ${pendingDelete?.fingerprint ?? ''} 的公钥。同步需要时间，已建立的连接不会因此断开。NoCloud 不会撤销已有 VM 中的公钥，请在机内移除旧公钥并核实。`"
      confirm-text="删除"
      severity="error"
      @confirm="remove"
      @cancel="pendingDelete = null"
    />
  </div>
</template>
<script setup lang="ts">
import { onMounted, ref, shallowRef } from 'vue'
import { addSshKey, deleteSshKey, listSshKeys } from '@labweaver/client-sdk'
import type { SshKey } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import CopyButton from '@/components/common/CopyButton.vue'
import DataTable, { type DataTableColumn } from '@/components/common/DataTable.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { formatTimestamp, idempotencyKey } from '@/utils/format'
import { sshKeyInputError } from '@/utils/sshKeys'
const columns: DataTableColumn[] = [
  { key: 'algorithm', title: '类型' },
  { key: 'fingerprint', title: '指纹', truncate: true },
  { key: 'comment', title: '备注' },
  { key: 'createdAt', title: '添加时间' },
  { key: 'actions', title: '操作' },
]
const keys = ref<AsyncState<SshKey[]>>({ kind: 'idle' })
const publicKey = ref('')
const inputError = ref('')
const adding = ref(false)
const addFailure = ref<DiagnosticViewModel | null>(null)
const pendingDelete = shallowRef<SshKey | null>(null)
const deleteFailure = ref<DiagnosticViewModel | null>(null)
async function load() {
  keys.value = { kind: 'loading', message: '加载公钥…' }
  const result = await listSshKeys()
  if (result.error) {
    keys.value = { kind: 'error', diagnostic: diagnosticFromError(result.error, 'SSH_KEYS_LOAD_FAILED', '加载公钥失败。') }
    return
  }
  keys.value = result.data.length ? { kind: 'success', data: result.data } : { kind: 'empty' }
}
async function add() {
  addFailure.value = null
  inputError.value = sshKeyInputError(publicKey.value)
  if (inputError.value) return
  adding.value = true
  try {
    const result = await addSshKey({ headers: { 'Idempotency-Key': idempotencyKey() }, body: { publicKey: publicKey.value.trim() } })
    if (result.error) {
      addFailure.value = diagnosticFromError(result.error, 'SSH_KEY_ADD_FAILED', '添加公钥失败。', false)
      return
    }
    publicKey.value = ''
    await load()
  } finally {
    adding.value = false
  }
}
async function remove() {
  const key = pendingDelete.value
  pendingDelete.value = null
  if (!key) return
  deleteFailure.value = null
  const result = await deleteSshKey({ path: { id: key.id }, headers: { 'Idempotency-Key': idempotencyKey() } })
  if (result.error) {
    deleteFailure.value = diagnosticFromError(result.error, 'SSH_KEY_DELETE_FAILED', '删除公钥失败。')
    return
  }
  await load()
}
onMounted(load)
</script>
<style scoped>
.keygen-hint {
  display: inline-flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
  color: var(--md-sys-color-on-surface-variant);
  font: var(--md-sys-body-small);
}
</style>
