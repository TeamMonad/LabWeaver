import { deleteArtifact } from '@labweaver/client-sdk'
import { diagnosticFromError, extractProblemDetails, type DiagnosticViewModel } from '@/types/async'
import { idempotencyKey } from '@/utils/format'

export const ARTIFACT_DELETE_DESCRIPTION = '删除后不可恢复；以此产物作为输入、尚未开始运行的任务会失败。'

/**
 * Delete an artifact. An artifact that is already gone (404) counts as
 * removed, so the caller simply refreshes its list. Returns the failure to
 * show, or null once the artifact no longer exists.
 */
export async function removeArtifact(artifactId: string): Promise<DiagnosticViewModel | null> {
  const result = await deleteArtifact({ path: { artifactId }, headers: { 'Idempotency-Key': idempotencyKey() } })
  if (!result.error) return null
  const problem = extractProblemDetails(result.error)
  if (problem?.status === 404) return null
  const diagnostic = diagnosticFromError(result.error, 'ARTIFACT_DELETE_FAILED', '删除产物失败。')
  if (problem?.status === 409 && diagnostic.code === 'conflict') {
    // The server refuses artifacts that are still being published.
    diagnostic.message = `产物还没有发布完成，不能删除。（${problem.detail ?? 'Artifact is not published'}）`
    diagnostic.nextStep = '刷新产物列表，等发布完成后再删除。'
  }
  return diagnostic
}
