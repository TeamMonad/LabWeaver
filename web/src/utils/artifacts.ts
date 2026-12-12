import { deleteArtifact, getArtifact } from '@labweaver/client-sdk'
import { diagnosticFromError, extractProblemDetails, type DiagnosticViewModel } from '@/types/async'
export const ARTIFACT_DELETE_DESCRIPTION = '删除后不可恢复；以此产物作为输入、尚未开始运行的任务会失败。'
type DeleteResult =
  | { absent: true; notice?: string; diagnostic?: DiagnosticViewModel }
  | { absent: false; notice?: never; diagnostic: DiagnosticViewModel }
export async function removeArtifact(artifactId: string, key: string): Promise<DeleteResult> {
  const path = { artifactId }
  const result = await deleteArtifact({ path, headers: { 'Idempotency-Key': key } })
  // The SDK returns an Axios response for 204, but error bodies can also be empty.
  const problem = extractProblemDetails(result.error) ?? extractProblemDetails(result)
  const status = result.status ?? (result.error !== undefined ? result.response?.status : undefined) ?? problem?.status
  if (status === 204) return { absent: true }
  if (status === 404 && problem?.diagnosticCode === 'not_found') return { absent: true }
  const fallback = status ? `删除请求返回 HTTP ${status}。` : '未能确认产物删除结果。'
  const diagnostic = diagnosticFromError(problem ?? result, 'ARTIFACT_DELETE_FAILED', fallback)
  if (status === 409 && diagnostic.code === 'conflict') {
    diagnostic.message = `产物还没有发布完成，不能删除。（${problem?.detail ?? 'Artifact is not published'}）`
    diagnostic.nextStep = '刷新产物列表，等发布完成后再删除。'
  }
  if (status && status >= 400 && status < 500 && status !== 408) return { absent: false, diagnostic }
  if (!status && diagnostic.code.startsWith('LW_SDK_') && !['LW_SDK_REQUEST_TIMEOUT', 'LW_SDK_TRANSPORT_FAILED'].includes(diagnostic.code)) {
    diagnostic.retryable = false
    return { absent: false, diagnostic }
  }
  // A lost response or a server failure can happen after the deletion commits.
  // Check this ID, not a single page of a possibly paginated list.
  const check = await getArtifact({ path })
  const readProblem = extractProblemDetails(check.error)
  if (readProblem?.status === 404 && readProblem.diagnosticCode === 'not_found') {
    const notice = '重新查询时已找不到该产物，无需重复删除。'
    if (!status) return { absent: true, notice: `未收到删除响应。${notice}` }
    diagnostic.retryable = false
    diagnostic.nextStep = `${notice}如需核实清理结果，请联系管理员。`
    return { absent: true, diagnostic }
  }
  if (check.data?.artifactId === artifactId) {
    diagnostic.nextStep = diagnostic.retryable ? '重新查询时该产物仍存在。点击“重试”再次删除。' : '重新查询时该产物仍存在。请联系管理员。'
  } else {
    diagnostic.nextStep = '暂时无法核实该产物是否仍存在，请刷新产物列表后再决定是否删除。'
    diagnostic.retryable = false
  }
  return { absent: false, diagnostic }
}
