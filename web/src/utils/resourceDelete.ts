import type { Resource } from '@labweaver/client-sdk'
import { diagnosticFromError, type DiagnosticViewModel } from '@/types/async'
export const DELETE_RETRY_NEXT_STEP = '点击“重试删除”再次删除；仍然失败时请联系平台管理员，并提供诊断码和请求 ID。'
export function deleteRetryable(resource: Pick<Resource, 'resourceId' | 'status'>, trackedId: string | null | undefined): boolean {
  return resource.status === 'deleting' && resource.resourceId !== trackedId
}
export function deleteIncomplete(result: unknown, code: string, message: string): DiagnosticViewModel {
  return { ...diagnosticFromError(result, code, message, false), nextStep: DELETE_RETRY_NEXT_STEP }
}
