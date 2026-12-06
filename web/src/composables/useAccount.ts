import { ref } from 'vue'
import { getMe, getSite, listCurrentAnnouncements, listNotifications } from '@labweaver/client-sdk'
import type { Announcement, Me, Site } from '@labweaver/client-sdk'
import { sessionEpoch } from '@/api/session'
import { diagnosticFromError, type AsyncState } from '@/types/async'

/**
 * Shared reads of the signed-in user (`/api/v1/me`), the public site settings
 * (`/api/v1/site`) and the unread notification count. Each is read once per
 * session epoch and refreshed by the pages that change it.
 */
const me = ref<AsyncState<Me>>({ kind: 'idle' })
let meEpoch = -1
let meRead: Promise<void> | null = null

export function useMe() {
  function load(force = false): Promise<void> {
    const epoch = sessionEpoch.value
    if (!force && epoch === meEpoch && meRead) return meRead
    if (!force && epoch === meEpoch && me.value.kind === 'success') return Promise.resolve()
    // Another actor's profile is never shown while the new one loads.
    if (epoch !== meEpoch || me.value.kind !== 'success') me.value = { kind: 'loading' }
    meEpoch = epoch
    const read = getMe().then((result) => {
      if (epoch !== sessionEpoch.value) return
      me.value = result.error
        ? { kind: 'error', diagnostic: diagnosticFromError(result.error, 'ME_LOAD_FAILED', '读取个人资料失败。') }
        : { kind: 'success', data: result.data }
    }).finally(() => {
      if (meRead === read) meRead = null
    })
    meRead = read
    return read
  }
  return { me, load }
}

const site = ref<Site | null>(null)
let siteRead: Promise<void> | null = null

/** Site name, logo and footer contact; anonymous, so read once per page load. */
export function useSite() {
  function load(force = false): Promise<void> {
    if (!force && (site.value || siteRead)) return siteRead ?? Promise.resolve()
    const read = getSite().then((result) => {
      if (!result.error) site.value = result.data
    }).finally(() => {
      if (siteRead === read) siteRead = null
    })
    siteRead = read
    return read
  }
  return { site, load }
}

/** Cadence of the notification bell and the announcement banner while the tab is visible. */
export const ACCOUNT_POLL_MS = 60_000

const unreadCount = ref<number | null>(null)
let unreadEpoch = -1

/** Unread notifications of the signed-in user; `null` until read or after an actor change. */
export function useUnreadNotifications() {
  async function refresh(): Promise<void> {
    const epoch = sessionEpoch.value
    if (epoch !== unreadEpoch) unreadCount.value = null
    unreadEpoch = epoch
    const result = await listNotifications({ query: { unread: true, limit: 1 } })
    if (epoch !== sessionEpoch.value || result.error) return
    unreadCount.value = result.data.unreadCount
  }
  return { unreadCount, refresh }
}

const currentAnnouncements = ref<Announcement[]>([])
let announcementsEpoch = -1

/**
 * Announcements in effect for the signed-in user, shared by the site banner and
 * the notifications page; the announcements page refreshes them after it
 * publishes or withdraws one, so the banner follows without a reload.
 */
export function useCurrentAnnouncements() {
  async function refresh(): Promise<void> {
    const epoch = sessionEpoch.value
    if (epoch !== announcementsEpoch) currentAnnouncements.value = []
    announcementsEpoch = epoch
    const result = await listCurrentAnnouncements()
    if (epoch !== sessionEpoch.value || result.error) return
    currentAnnouncements.value = result.data
  }
  return { announcements: currentAnnouncements, refresh }
}
