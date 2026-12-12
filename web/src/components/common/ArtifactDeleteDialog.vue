<template>
  <ConfirmDialog
    :open="confirming"
    :title="`删除产物 ${target?.name ?? ''}？`"
    :description="ARTIFACT_DELETE_DESCRIPTION"
    confirm-text="删除"
    severity="error"
    @confirm="runDelete"
    @cancel="confirming = false"
  />
  <p v-if="notice" role="status">{{ notice }}</p>
  <DiagnosticBanner v-if="diagnostic" :diagnostic="diagnostic" @retry="runDelete" />
</template>
<script setup lang="ts">
import { ref, shallowRef } from 'vue'
import type { Artifact } from '@labweaver/client-sdk'
import type { DiagnosticViewModel } from '@/types/async'
import { ARTIFACT_DELETE_DESCRIPTION, removeArtifact } from '@/utils/artifacts'
import { idempotencyKey } from '@/utils/format'
import ConfirmDialog from './ConfirmDialog.vue'
import DiagnosticBanner from './DiagnosticBanner.vue'

const emit = defineEmits<{ removed: [artifactId: string] }>()
const target = shallowRef<Artifact | null>(null)
const confirming = ref(false)
const deleting = ref(false)
const diagnostic = shallowRef<DiagnosticViewModel | null>(null)
const notice = ref('')
let key: string
function reset() {
  diagnostic.value = null
  notice.value = ''
}
function ask(artifact: Artifact) {
  reset()
  target.value = artifact
  key = idempotencyKey()
  confirming.value = true
}
async function runDelete() {
  const artifact = target.value
  if (!artifact || deleting.value) return
  confirming.value = false
  deleting.value = true
  reset()
  try {
    const result = await removeArtifact(artifact.artifactId, key)
    if (result.diagnostic) {
      diagnostic.value = { ...result.diagnostic, message: `产物「${artifact.name}」：${result.diagnostic.message}` }
    }
    if (result.notice) notice.value = `产物「${artifact.name}」：${result.notice}`
    if (result.absent) emit('removed', artifact.artifactId)
  } finally {
    deleting.value = false
  }
}
defineExpose({ ask, deleting, reset })
</script>
