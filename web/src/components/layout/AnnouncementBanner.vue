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
        <span class="announcement-banner__body">{{ announcement.body }}</span>
      </div>
      <button type="button" class="text-button small" @click="dismiss(announcement.id)">知道了</button>
    </section>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { listCurrentAnnouncements } from '@labweaver/client-sdk'
import type { Announcement } from '@labweaver/client-sdk'
import SvgIcon from '@/components/common/SvgIcon.vue'
import { formatTimestamp } from '@/utils/format'

/** Site-wide banner of the current announcements; a dismissed one stays hidden for this browser session. */
const DISMISSED_KEY = 'labweaver_dismissed_announcements'

const announcements = ref<Announcement[]>([])
const dismissed = ref<string[]>(readDismissed())

const visible = computed(() => announcements.value.filter((announcement) => !dismissed.value.includes(announcement.id)))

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

onMounted(async () => {
  const result = await listCurrentAnnouncements()
  if (!result.error) announcements.value = result.data
})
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
