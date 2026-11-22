<template>
  <RouterLink
    to="/account/notifications"
    class="icon-button notification-bell"
    :aria-label="label"
    :title="label"
    data-testid="notification-bell"
  >
    <SvgIcon name="notifications" size="md" aria-hidden="true" />
    <span v-if="unreadCount" class="notification-bell__badge" data-testid="notification-bell-count">{{ unreadCount > 99 ? '99+' : unreadCount }}</span>
  </RouterLink>
</template>

<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted } from 'vue'
import { RouterLink } from 'vue-router'
import SvgIcon from '@/components/common/SvgIcon.vue'
import { useUnreadNotifications } from '@/composables/useAccount'

/** Unread notifications of the signed-in user, read every 60 seconds while the tab is visible. */
const BELL_POLL_MS = 60_000

const { unreadCount, refresh } = useUnreadNotifications()
let timer: ReturnType<typeof setInterval> | undefined

const label = computed(() => (unreadCount.value ? `通知：${unreadCount.value} 条未读` : '通知'))

function tick() {
  if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return
  void refresh()
}

onMounted(() => {
  void refresh()
  timer = setInterval(tick, BELL_POLL_MS)
})
onBeforeUnmount(() => clearInterval(timer))
</script>

<style scoped>
.notification-bell {
  position: relative;
}

.notification-bell__badge {
  position: absolute;
  top: 2px;
  right: 0;
  min-width: 18px;
  height: 18px;
  padding: 0 4px;
  border-radius: var(--md-sys-shape-full);
  background: var(--md-sys-color-error);
  color: var(--md-sys-color-on-error);
  font: var(--md-sys-label-small);
  line-height: 18px;
  text-align: center;
}
</style>
