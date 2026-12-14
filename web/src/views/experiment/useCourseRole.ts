import { computed, onScopeDispose, shallowRef } from 'vue'
import { experimentListMembers, type CourseMember, type CourseRole } from '@labweaver/client-sdk'
import { useMe } from '@/composables/useAccount'
import { collectCursorPages } from '@/utils/cursorPagination'
import { diagnosticFromError, makeDiagnostic, type AsyncState } from '@/types/async'

/** Course membership, not the user's global teacher claim, controls course actions. */
export function useCourseRole(courseId: () => string | null) {
  const { me, load: loadMe } = useMe()
  const roleState = shallowRef<AsyncState<CourseRole | null>>({ kind: 'idle' })
  const members = shallowRef<CourseMember[]>([])
  const ownMember = computed(() => {
    const identity = me.value.kind === 'success' ? me.value.data : null
    return identity && members.value.find(m => m.issuer === identity.issuer && m.subjectId === identity.subject)
  })
  const role = computed(() => roleState.value.kind === 'success' ? roleState.value.data : null)
  const admin = computed(() => me.value.kind === 'success' && me.value.data.roles.includes('platform_admin'))
  const isTeacher = computed(() => roleState.value.kind === 'success' && (role.value === 'teacher' || admin.value))
  const isAssistant = computed(() => !isTeacher.value && role.value === 'assistant')
  const sectionIds = computed(() => ownMember.value?.sectionIds ?? [])
  const isStaff = computed(() => isTeacher.value || isAssistant.value)
  const canReview = computed(() => isTeacher.value || (isAssistant.value && sectionIds.value.length > 0))
  const students = computed(() => members.value.filter(m => m.role === 'student' && (!isAssistant.value || m.sectionIds?.some(id => sectionIds.value.includes(id)))))
  let generation = 0
  function reset() {
    generation++
    members.value = []
    roleState.value = { kind: 'idle' }
  }
  onScopeDispose(reset)

  async function read(quiet: boolean) {
    if (!quiet) reset()
    const current = ++generation
    const id = courseId()
    if (!quiet) roleState.value = { kind: 'loading', message: '读取课程角色…' }
    await loadMe()
    if (current !== generation || courseId() !== id) return
    if (me.value.kind === 'error') {
      members.value = []
      roleState.value = me.value
      return
    }
    if (!id) {
      roleState.value = { kind: 'success', data: null }
      return
    }
    try {
      const page = await collectCursorPages(cursor => experimentListMembers({ path: { id }, query: { limit: 200, cursor } }))
      if (current !== generation || courseId() !== id) return
      members.value = page.items
      const match = ownMember.value
      if (!match && !admin.value) {
        members.value = []
        roleState.value = { kind: 'error', diagnostic: makeDiagnostic('COURSE_ACCESS_CHANGED', '你已不在课程成员中。请返回课程列表或联系教师重新加入。', true) }
        return
      }
      roleState.value = { kind: 'success', data: match?.role ?? null }
    } catch (error) {
      if (current !== generation || courseId() !== id) return
      members.value = []
      const diagnostic = diagnosticFromError(error, 'COURSE_ROLE_FAILED', '读取课程角色失败。')
      if (diagnostic.status === 403 || diagnostic.status === 404) diagnostic.nextStep = '课程权限可能已变更。请返回课程列表或联系教师确认成员身份。'
      roleState.value = { kind: 'error', diagnostic }
    }
  }
  function onScopeChanged(reload: () => void) {
    async function recheck() {
      const id = courseId()
      if (document.visibilityState !== 'visible' || !id || roleState.value.kind !== 'success') return
      const previous = members.value
      const previousRole = role.value
      const previousSections = sectionIds.value
      const request = read(true)
      const current = generation
      await request
      if (current !== generation || id !== courseId()) return
      const next = members.value
      const scopeChanged = previousRole !== role.value || previousSections.join() !== sectionIds.value.join()
      // Only assistants' access to work depends on other members' sections.
      // An ordinary roster addition should not discard a teacher's invitation or an unsaved release.
      if (scopeChanged || (isAssistant.value && (next.length !== previous.length || next.some((m, i) =>
        m.id !== previous[i].id || m.role !== previous[i].role || m.sectionIds?.join() !== previous[i].sectionIds?.join())))) reload()
    }
    document.addEventListener('visibilitychange', recheck)
    onScopeDispose(() => document.removeEventListener('visibilitychange', recheck))
  }
  return { roleState, role, isStaff, isTeacher, isAssistant, canReview, admin, members, ownMember, sectionIds, students, load: () => read(false), reset, onScopeChanged }
}
