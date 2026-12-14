import { ref, watch } from 'vue'
import { getMe, getSite, listCurrentAnnouncements, listNotifications } from '@labweaver/client-sdk'
import type { Announcement, ConsentState, Me, Site } from '@labweaver/client-sdk'
import { sessionEpoch } from '@/api/session'
import { diagnosticFromError, type AsyncState } from '@/types/async'
const me = ref<AsyncState<Me>>({ kind: 'idle' })
let meRead: Promise<void> | null = null
watch(sessionEpoch, () => {
  meRead = null
  me.value = { kind: 'idle' }
}, { flush: 'sync' })
export function useMe() {
  function load(force = false): Promise<void> {
    const epoch = sessionEpoch.value
    if (!force && meRead) return meRead
    if (!force && me.value.kind === 'success') return Promise.resolve()
    if (me.value.kind !== 'success') me.value = { kind: 'loading' }
    const read = getMe().then((result) => {
      if (epoch !== sessionEpoch.value || meRead !== read) return
      me.value = result.error
        ? { kind: 'error', diagnostic: diagnosticFromError(result.error, 'ME_LOAD_FAILED', '读取个人资料失败。') }
        : { kind: 'success', data: result.data }
    }).finally(() => {
      if (meRead === read) meRead = null
    })
    meRead = read
    return read
  }
  function applyConsent(consent: ConsentState) {
    // The policy endpoint is authoritative. A slower /me from before acceptance
    // must not overwrite the receipt or cause the prompt to open a second time.
    meRead = null
    if (me.value.kind === 'success') me.value.data.consent = consent
    else void load()
  }
  return { me, load, applyConsent }
}
const site = ref<Site | null>(null)
let siteRead: Promise<void> | null = null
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
export const ACCOUNT_POLL_MS = 60_000
const unreadCount = ref<number | null>(null)
let unreadEpoch = -1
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
