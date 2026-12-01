<template>
  <div v-if="visible.length" class="announcement-banners" data-testid="announcement-banners">
    <section
      v-for="announcement in visible"
      :key="announcement.id"
      class="announcement-banner"
      :class="{ 'announcement-banner--disruptive': announcement.disruptive }"
      role="status"
      :aria-label="`公告：${announcement.title}`"
    >
      <SvgIcon :name="announcement.disruptive ? 'construction' : 'campaign'" size="md" aria-hidden="true" />
      <div class="announcement-banner__content">
        <strong>
          <span v-if="announcement.disruptive" class="announcement-banner__tag">维护</span>
          {{ announcement.title }}
        </strong>
        <span class="announcement-banner__time">{{ formatTimestamp(announcement.startsAt) }} – {{ formatTimestamp(announcement.endsAt) }}</span>
        <!-- Maintenance is announced before it starts; say so, so it is not read as already running. -->
        <span v-if="Date.parse(announcement.startsAt) > now" class="announcement-banner__pending" :data-testid="`announcement-pending-${announcement.id}`">
          未开始，将于 {{ formatTimestamp(announcement.startsAt) }} 开始
        </span>
        <span class="announcement-banner__body">{{ announcement.body }}</span>
      </div>
      <button type="button" class="text-button small" @click="dismiss(announcement.id)">知道了</button>
    </section>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, onScopeDispose, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import SvgIcon from '@/components/common/SvgIcon.vue'
import { ACCOUNT_POLL_MS, useCurrentAnnouncements } from '@/composables/useAccount'
import { useVisiblePolling } from '@/composables/useVisiblePolling'
import { formatTimestamp } from '@/utils/format'

/**
 * Site-wide banner of the current announcements; a dismissed one stays hidden for
 * this browser session. The list is re-read on every page change and on the
 * notification bell's cadence while the tab is visible, so an announcement
 * published or withdrawn in another session shows up or disappears without a reload.
 */
const DISMISSED_KEY = 'labweaver_dismissed_announcements'

const { announcements, refresh } = useCurrentAnnouncements()
const route = useRoute()
const dismissed = ref<string[]>(readDismissed())
/** Clock for the「未开始」label; advanced when the next announced start passes. */
const now = ref(Date.now())
/** Longest delay `setTimeout` accepts. */
const MAX_TIMER_MS = 2_147_483_647
let startTimer: ReturnType<typeof setTimeout> | undefined

const visible = computed(() => announcements.value.filter((announcement) => !dismissed.value.includes(announcement.id)))

function reload(): Promise<void> {
  now.value = Date.now()
  return refresh()
}

function scheduleNextStart() {
  clearTimeout(startTimer)
  const next = Math.min(...announcements.value.map((announcement) => Date.parse(announcement.startsAt)).filter((start) => start > now.value))
  if (!Number.isFinite(next)) return
  startTimer = setTimeout(() => {
    now.value = Date.now()
  }, Math.min(next - now.value, MAX_TIMER_MS))
}

function readDismissed(): string[] {
  try {
    const value: unknown = JSON.parse(sessionStorage.getItem(DISMISSED_KEY) ?? '[]')
    return Array.isArray(value) ? value.filter((id): id is string => typeof id === 'string') : []
  } catch {
    return []
  }
}

function dismiss(id: string) {
  dismissed.value = [...dismissed.value, id]
  sessionStorage.setItem(DISMISSED_KEY, JSON.stringify(dismissed.value))
}

watch([announcements, now], scheduleNextStart, { immediate: true })
watch(() => route.path, () => void reload())
useVisiblePolling(reload, ref(true), ACCOUNT_POLL_MS, ACCOUNT_POLL_MS)
onScopeDispose(() => clearTimeout(startTimer))
onMounted(reload)
</script>

<style scoped>
.announcement-banners {
  display: grid;
  gap: var(--space-2);
  max-width: var(--content-max-width);
  margin: 0 auto var(--space-4);
}

.announcement-banner {
  display: grid;
  grid-template-columns: auto minmax(0, 1fr) auto;
  align-items: start;
  gap: var(--space-3);
  padding: var(--space-3) var(--space-4);
  border-inline-start: 3px solid var(--md-sys-color-primary);
  border-radius: var(--md-sys-shape-medium);
  background: var(--md-sys-color-secondary-container);
  color: var(--md-sys-color-on-secondary-container);
}

.announcement-banner--disruptive {
  border-inline-start-color: var(--md-sys-color-warning);
}

.announcement-banner__content {
  display: grid;
  gap: 2px;
  font: var(--md-sys-body-medium);
}

.announcement-banner__time {
  font: var(--md-sys-body-small);
}

.announcement-banner__pending {
  font: var(--md-sys-label-medium);
  color: var(--md-sys-color-warning);
}

.announcement-banner__body {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

.announcement-banner__tag {
  margin-inline-end: var(--space-2);
  padding: 0 var(--space-2);
  border-radius: var(--md-sys-shape-full);
  background: var(--md-sys-color-warning-container);
  color: var(--md-sys-color-warning);
  font: var(--md-sys-label-small);
}
</style>
