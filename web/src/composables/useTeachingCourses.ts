import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { experimentGetCourse, experimentListCourses, type Course } from '@labweaver/client-sdk'
import { accountDisabled } from '@/api/accountDisabled'
import { sessionEpoch } from '@/api/session'
import { useMe } from '@/composables/useAccount'
import { diagnosticFromError, makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
import { collectCursorPages } from '@/utils/cursorPagination'

export function useTeachingCourses() {
  const { me, load: loadMe } = useMe()
  const actor = computed(() => me.value.kind === 'success' && me.value.data.accountStatus !== 'disabled' && !accountDisabled.value ? me.value.data : null)
  const admin = computed(() => !!actor.value?.roles.includes('platform_admin'))
  const platformTeacher = computed(() => admin.value || !!actor.value?.roles.includes('teacher'))
  // Visibility alone is not an editing grant. Only the role for the current
  // viewer on this course (or a verified administrator) can grant it.
  function teaches(course: Course) {
    return admin.value || course.viewerRole === 'teacher'
  }
  const courses = shallowRef<Course[]>([])
  const taught = shallowRef(new Set<string>())
  const writableCourses = computed(() => actor.value ? courses.value.filter(course => !course.archivedAt && taught.value.has(course.id)) : [])
  const busy = ref(false)
  const error = shallowRef<DiagnosticViewModel | null>(null)
  let pending = new AbortController()
  function reset() {
    pending.abort()
    courses.value = []
    taught.value = new Set()
    error.value = null
    busy.value = false
  }
  function failed(cause: unknown) {
    const diagnostic = diagnosticFromError(cause, 'TEACHING_COURSES_FAILED', '无法核实课程权限。')
    diagnostic.nextStep = '未核实的课程不可编辑。请确认登录账号后重试，或联系任课教师核对成员身份。'
    diagnostic.retryable = true
    error.value = diagnostic
  }
  function revoke(id: string) {
    if (busy.value) {
      pending.abort()
      pending = new AbortController()
      busy.value = false
    }
    const next = new Set(taught.value)
    next.delete(id)
    taught.value = next
    error.value = makeDiagnostic('COURSE_ACCESS_CHANGED', '课程已归档或任课权限已变化，已停止编辑。请核对课程并重新加载权限。', true)
  }
  async function refresh(force = true) {
    pending.abort()
    pending = new AbortController()
    const { signal } = pending
    busy.value = true
    error.value = null
    try {
      await loadMe(force)
      if (signal.aborted) return
      if (!actor.value) {
        if (me.value.kind === 'error') error.value = { ...me.value.diagnostic, retryable: true }
        courses.value = []
        taught.value = new Set()
        return
      }
      const { items } = await collectCursorPages(cursor => experimentListCourses({ query: { limit: 200, cursor }, signal }))
      if (signal.aborted) return
      const allowed = new Set<string>()
      for (const course of items) {
        if (teaches(course)) allowed.add(course.id)
      }
      courses.value = items
      taught.value = allowed
    } catch (cause) {
      if (signal.aborted) return
      courses.value = []
      taught.value = new Set()
      failed(cause)
    } finally {
      if (!signal.aborted) busy.value = false
    }
  }
  // Re-read the selected course immediately before the write. Never replay a mutation.
  async function verify(id: string) {
    if (busy.value || !writableCourses.value.some(course => course.id === id)) return false
    const { signal } = pending
    try {
      await loadMe(true)
      if (signal.aborted) return false
      if (!actor.value) {
        revoke(id)
        return false
      }
      const course = await experimentGetCourse({ path: { id }, signal })
      if (signal.aborted) return false
      if (course.error) throw course.error
      const allowed = course.data.id === id && !course.data.archivedAt && teaches(course.data)
      if (!allowed) revoke(id)
      return allowed
    } catch (cause) {
      if (!signal.aborted) {
        revoke(id)
        failed(cause)
      }
      return false
    }
  }
  function onVisible() {
    if (document.visibilityState === 'visible') void refresh()
  }
  watch(sessionEpoch, () => {
    reset()
    void refresh(false)
  }, { immediate: true })
  watch([() => actor.value?.issuer, () => actor.value?.subject, admin], (_, [previousIssuer]) => {
    // An epoch change already started the next account's read; its loading
    // transition must not cancel that same request.
    if (!previousIssuer || me.value.kind === 'loading') return
    reset()
    if (actor.value) void refresh(false)
    else if (me.value.kind === 'error') error.value = { ...me.value.diagnostic, retryable: true }
  })
  document.addEventListener('visibilitychange', onVisible)
  onScopeDispose(() => {
    pending.abort()
    document.removeEventListener('visibilitychange', onVisible)
  })
  return { admin, platformTeacher, courses, taught, writableCourses, busy, error, refresh, verify, revoke }
}
