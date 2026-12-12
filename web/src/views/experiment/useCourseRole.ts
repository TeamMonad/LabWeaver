import { computed, ref, type ComputedRef, type Ref } from 'vue'
import { experimentListMembers } from '@labweaver/client-sdk'
import type { CourseMember, CourseRole } from '@labweaver/client-sdk'
import { useMe } from '@/composables/useAccount'
import { collectCursorPages } from '@/utils/cursorPagination'
import { diagnosticFromError, type AsyncState } from '@/types/async'
export interface CourseRoleView {
  roleState: Ref<AsyncState<CourseRole | null>>
  role: ComputedRef<CourseRole | null>
  /** Teacher or assistant in this course: sees staff actions. */
  isStaff: ComputedRef<boolean>
  isTeacher: ComputedRef<boolean>
  members: Ref<CourseMember[]>
  load: () => Promise<void>
}

/** Resolves the current user's role inside one course by matching their identity against the member list. */
export function useCourseRole(courseId: () => string | null): CourseRoleView {
  const { me, load: loadMe } = useMe()
  const roleState = ref<AsyncState<CourseRole | null>>({ kind: 'idle' })
  const members = ref<CourseMember[]>([])

  async function load() {
    const id = courseId()
    members.value = []
    roleState.value = { kind: 'loading', message: '读取课程角色…' }
    await loadMe()
    if (courseId() !== id) return
    if (me.value.kind === 'error') {
      roleState.value = me.value
      return
    }
    if (!id) {
      members.value = []
      roleState.value = { kind: 'success', data: null }
      return
    }
    try {
      const page = await collectCursorPages((cursor) =>
        experimentListMembers({ path: { id }, query: { limit: 200, ...(cursor ? { cursor } : {}) } }),
      )
      if (courseId() !== id) return
      members.value = page.items
      const identity = me.value.kind === 'success' ? me.value.data : null
      const match = identity
        ? page.items.find((m) => m.issuer === identity.issuer && m.subjectId === identity.subject)
        : null
      roleState.value = { kind: 'success', data: match?.role ?? null }
    } catch (error) {
      if (courseId() === id) roleState.value = { kind: 'error', diagnostic: diagnosticFromError(error, 'COURSE_ROLE_FAILED', '读取课程角色失败。') }
    }
  }

  const role = computed(() => (roleState.value.kind === 'success' ? roleState.value.data : null))
  const isTeacher = computed(() => role.value === 'teacher' || (me.value.kind === 'success' && me.value.data.roles.includes('platform_admin')))
  const isStaff = computed(() => isTeacher.value || role.value === 'assistant')

  return { roleState, role, isStaff, isTeacher, members, load }
}