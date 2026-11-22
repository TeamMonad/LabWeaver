<template>
  <div class="lw-page">
    <header class="lw-page-header">
      <h1>通知</h1>
      <p>平台和管理员发给你的通知。顶栏铃铛每 60 秒刷新一次未读数。</p>
    </header>

    <section v-if="announcements.length" class="md-card lw-card" aria-labelledby="current-announcements-title">
      <h2 id="current-announcements-title">当前公告</h2>
      <ul class="notification-list">
        <li v-for="announcement in announcements" :key="announcement.id" class="notification-item">
          <strong>
            <span v-if="announcement.disruptive" class="lw-badge">维护</span>
            {{ announcement.title }}
          </strong>
          <span class="lw-hint">{{ formatTimestamp(announcement.startsAt) }} – {{ formatTimestamp(announcement.endsAt) }}</span>
          <span class="lw-pre">{{ announcement.body }}</span>
        </li>
      </ul>
    </section>

    <section class="md-card lw-card" aria-labelledby="notifications-title">
      <div class="notification-toolbar">
        <h2 id="notifications-title">通知列表</h2>
        <label class="notification-filter">
          <input v-model="unreadOnly" type="checkbox" data-testid="notifications-unread-only" @change="load" />
          <span>只看未读</span>
        </label>
        <button type="button" class="outlined-button small" :disabled="marking || !unreadCount" data-testid="notifications-read-all" @click="markRead({ all: true })">全部标为已读</button>
      </div>
      <AsyncStateView :state="items" :empty-text="unreadOnly ? '没有未读通知。' : '还没有通知。'" @retry="load">
        <template #success="{ data }">
          <ul class="notification-list">
            <li
              v-for="notification in data"
              :key="notification.id"
              class="notification-item"
              :class="{ unread: !notification.readAt }"
              :data-testid="`notification-${notification.id}`"
            >
              <strong>
                <span v-if="!notification.readAt" class="lw-badge">未读</span>
                {{ notification.title }}
              </strong>
              <span class="lw-hint">{{ formatTimestamp(notification.createdAt) }}</span>
              <span class="lw-pre">{{ notification.body }}</span>
              <span class="lw-actions">
                <RouterLink v-if="internalLink(notification.link)" :to="internalLink(notification.link) as string" class="text-button small">打开</RouterLink>
                <button v-if="!notification.readAt" type="button" class="text-button small" :disabled="marking" @click="markRead({ ids: [notification.id] })">标为已读</button>
              </span>
            </li>
          </ul>
          <div v-if="nextCursor" class="lw-load-more">
            <button type="button" class="outlined-button small" :disabled="loadingMore" @click="loadMore">加载更多通知</button>
          </div>
        </template>
      </AsyncStateView>
      <DiagnosticBanner v-if="actionFailure" :diagnostic="actionFailure" />
    </section>
  </div>
</template>

<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { RouterLink } from 'vue-router'
import { listCurrentAnnouncements, listNotifications, markNotificationsRead } from '@labweaver/client-sdk'
import type { Announcement, MarkNotificationsRead, Notification } from '@labweaver/client-sdk'
import AsyncStateView from '@/components/common/AsyncStateView.vue'
import DiagnosticBanner from '@/components/common/DiagnosticBanner.vue'
import { useUnreadNotifications } from '@/composables/useAccount'
import { diagnosticFromError, type AsyncState, type DiagnosticViewModel } from '@/types/async'
import { readCursorPage } from '@/utils/cursorPagination'
import { formatTimestamp, idempotencyKey } from '@/utils/format'

const { unreadCount, refresh: refreshUnread } = useUnreadNotifications()
const announcements = ref<Announcement[]>([])
const items = ref<AsyncState<Notification[]>>({ kind: 'idle' })
const unreadOnly = ref(false)
const nextCursor = ref<string | null>(null)
const loadingMore = ref(false)
const marking = ref(false)
const actionFailure = ref<DiagnosticViewModel | null>(null)
let seen = new Set<string>()
let generation = 0

/** Only same-origin portal paths are followed; anything else is shown as text in the body. */
function internalLink(link: string | null | undefined): string | null {
  return link && link.startsWith('/') && !link.startsWith('//') ? link : null
}

function readPage(cursor: string | undefined) {
  return readCursorPage(
    (next) => listNotifications({ query: { limit: 50, ...(unreadOnly.value ? { unread: true } : {}), ...(next ? { cursor: next } : {}) } }),
    cursor,
    seen,
  )
}

async function load() {
  const current = ++generation
  seen = new Set<string>()
  items.value = { kind: 'loading', message: '加载通知…' }
  try {
    const page = await readPage(undefined)
    if (current !== generation) return
    nextCursor.value = page.nextCursor
    items.value = page.items.length ? { kind: 'success', data: page.items } : { kind: 'empty' }
  } catch (error) {
    if (current === generation) items.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'NOTIFICATIONS_LOAD_FAILED', '加载通知失败。') }
  }
}

async function loadMore() {
  const cursor = nextCursor.value
  const loaded = items.value
  if (!cursor || loaded.kind !== 'success') return
  const current = generation
  loadingMore.value = true
  try {
    const page = await readPage(cursor)
    if (current !== generation) return
    nextCursor.value = page.nextCursor
    items.value = { kind: 'success', data: [...loaded.data, ...page.items] }
  } catch (error) {
    if (current === generation) actionFailure.value = diagnosticFromError(error, 'NOTIFICATIONS_MORE_FAILED', '加载更多通知失败。')
  } finally {
    loadingMore.value = false
  }
}

async function markRead(body: MarkNotificationsRead) {
  marking.value = true
  actionFailure.value = null
  try {
    const result = await markNotificationsRead({ headers: { 'Idempotency-Key': idempotencyKey() }, body })
    if (result.error) {
      actionFailure.value = diagnosticFromError(result.error, 'NOTIFICATIONS_MARK_FAILED', '标记已读失败。')
      return
    }
    await Promise.all([load(), refreshUnread()])
  } finally {
    marking.value = false
  }
}

onMounted(async () => {
  void refreshUnread()
  const current = await listCurrentAnnouncements()
  if (!current.error) announcements.value = current.data
})
onMounted(load)
</script>

<style scoped>
.notification-toolbar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-3);
}

.notification-toolbar h2 {
  flex: 1;
}

.notification-filter {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  font: var(--md-sys-body-medium);
}

.notification-list {
  display: grid;
  gap: var(--space-2);
  list-style: none;
}

.notification-item {
  display: grid;
  gap: var(--space-1);
  padding: var(--space-3);
  border: 1px solid var(--md-sys-color-outline-variant);
  border-radius: var(--md-sys-shape-small);
  font: var(--md-sys-body-medium);
}

.notification-item.unread {
  border-color: var(--md-sys-color-primary);
}
</style>
