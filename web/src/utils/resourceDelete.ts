import type { Resource } from '@labweaver/client-sdk'
import { diagnosticFromError, type DiagnosticViewModel } from '@/types/async'

/** Next step of a delete that did not finish: the resource stays `deleting` and can be deleted again. */
export const DELETE_RETRY_NEXT_STEP = '点击“重试删除”再次删除；仍然失败时请联系平台管理员，并提供诊断码和请求 ID。'

/**
 * A resource left `deleting` with no delete operation followed on this page
 * (the page was reloaded, or the followed operation failed) offers “重试删除”.
 */
export function deleteRetryable(resource: Pick<Resource, 'resourceId' | 'status'>, trackedId: string | null | undefined): boolean {
  return resource.status === 'deleting' && resource.resourceId !== trackedId
}

/** The diagnostic of a delete operation that ended without deleting the resource. */
export function deleteIncomplete(result: unknown, code: string, message: string): DiagnosticViewModel {
  return { ...diagnosticFromError(result, code, message, false), nextStep: DELETE_RETRY_NEXT_STEP }
}
