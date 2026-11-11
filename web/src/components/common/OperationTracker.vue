<template>
  <OperationStatus :state="follower.state" :label="label" @retry="follower.retry()" />
</template>

<script setup lang="ts">
import { watch } from 'vue'
import OperationStatus from '@/components/common/OperationStatus.vue'
import { useOperationFollower } from '@/composables/useOperationFollower'
import type { StatusSnapshot } from '@/utils/statusUrl'

/** Follows one `statusUrl` for as long as it is shown. */
const props = defineProps<{ statusUrl: string; label: string }>()
const emit = defineEmits<{ done: [snapshot: StatusSnapshot] }>()

const follower = useOperationFollower((snapshot) => emit('done', snapshot))
watch(() => props.statusUrl, (statusUrl) => follower.follow(statusUrl), { immediate: true })
</script>
