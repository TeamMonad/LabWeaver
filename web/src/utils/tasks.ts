import type { CreateResource, EffectiveProjectRole, Resource, TaskResourceSpec, Violation } from '@labweaver/client-sdk'
import type { DiagnosticViewModel } from '@/types/async'
import { adminFailure } from '@/utils/adminDiagnostics'
import { envRow, validateEnvRows, type EnvRow } from '@/utils/sandboxEnv'
import { taskPhaseLabel } from '@/utils/queues'
import { validCpuQuantity, validMemoryQuantity } from '@/utils/quantity'

export type TaskClass = 'batch' | 'build'

export interface TaskInputRow {
  /** Stable key for list rendering; never sent. */
  key: number
  artifactId: string
  path: string
}

export interface TaskForm {
  taskClass: TaskClass
  imageId: string
  /** `build` only: name of the project image the build registers. */
  imageName: string
  /** One argument per line, passed as `argv` without a shell. */
  argv: string
  env: EnvRow[]
  cpu: string
  memory: string
  timeoutSeconds: string
  inputs: TaskInputRow[]
  /** One relative path under `/workspace` per line. */
  outputPaths: string
  nodeGroup: string
  egressPolicy: string
}

export interface TaskErrors {
  taskClass?: string
  imageId?: string
  imageName?: string
  argv?: string
  env?: Record<number, string>
  envTotal?: string
  cpu?: string
  memory?: string
  timeoutSeconds?: string
  inputs?: Record<number, string>
  inputsTotal?: string
  outputPaths?: string
  nodeGroup?: string
  egressPolicy?: string
}

export type TaskField = Exclude<keyof TaskErrors, 'env' | 'inputs'>

const MAX_INPUTS = 64
const MAX_OUTPUTS = 16
const MAX_TIMEOUT_SECONDS = 86_400
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i

let nextInputKey = 1

export function inputRow(artifactId = '', path = ''): TaskInputRow {
  return { key: nextInputKey++, artifactId, path }
}

export function emptyTaskForm(): TaskForm {
  return {
    taskClass: 'batch',
    imageId: '',
    imageName: '',
    argv: '',
    env: [envRow()],
    cpu: '1',
    memory: '2Gi',
    timeoutSeconds: '3600',
    inputs: [],
    outputPaths: '',
    nodeGroup: '',
    egressPolicy: '',
  }
}

/** A relative path under `/workspace`: no leading `/`, no empty, `.` or `..` segment, at most 96 characters. */
export function relativeWorkspacePath(path: string): boolean {
  return path.length > 0 && path.length <= 96 && path.split('/').every((part) => part !== '' && part !== '.' && part !== '..')
}

/** The checks `tasks::check_spec` applies; the server still decides. GPU is never requested. */
export function validateTaskForm(form: TaskForm): { spec: TaskResourceSpec } | { errors: TaskErrors } {
  const errors: TaskErrors = {}
  const build = form.taskClass === 'build'
  const argv = form.argv.split('\n').filter((line) => line.trim() !== '')
  if (!build) {
    if (!form.imageId) errors.imageId = '请选择一个可用的容器镜像。'
    if (argv.length === 0) errors.argv = '请填写要运行的命令，每行一个参数，例如 python3、main.py。'
  } else if (!/^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/.test(form.imageName)) {
    // Same rule as `profile::valid_dns_label`, which names the built project image.
    errors.imageName = '镜像名为 1–63 个小写字母、数字或连字符，不能以连字符开头或结尾。'
  }
  const env = validateEnvRows(form.env.map((row) => ({ ...row, secret: false })))
  if ('errors' in env) {
    if (Object.keys(env.errors.rows).length > 0) errors.env = env.errors.rows
    if (env.errors.total) errors.envTotal = env.errors.total
  }
  if (!validCpuQuantity(form.cpu)) errors.cpu = 'CPU 使用整数或 m 单位，例如 1 或 500m（0.5 核写作 500m）。'
  if (!validMemoryQuantity(form.memory)) errors.memory = '内存为正整数，可带 Ki/Mi/Gi/Ti，例如 2Gi。'
  const timeout = /^\d+$/.test(form.timeoutSeconds) ? Number(form.timeoutSeconds) : NaN
  if (!(timeout >= 1 && timeout <= MAX_TIMEOUT_SECONDS)) errors.timeoutSeconds = '时限为 1–86400 秒。'

  const inputs = form.inputs.filter((row) => row.artifactId.trim() || row.path.trim())
  const inputErrors: Record<number, string> = {}
  const seen = new Set<string>()
  for (const row of inputs) {
    const path = row.path.trim()
    if (!UUID.test(row.artifactId.trim())) inputErrors[row.key] = '产物 ID 为任务或会话详情页中列出的 UUID。'
    else if (!relativeWorkspacePath(path)) inputErrors[row.key] = '放置路径为 /workspace 下的相对路径，例如 data/input.csv，不能含 .. 。'
    else if (seen.has(path)) inputErrors[row.key] = `路径 ${path} 重复。`
    seen.add(path)
  }
  if (Object.keys(inputErrors).length > 0) errors.inputs = inputErrors
  if (inputs.length > MAX_INPUTS) errors.inputsTotal = `输入产物最多 ${MAX_INPUTS} 个。`
  else if (build && !inputs.some((row) => row.path.trim() === 'Containerfile')) errors.inputsTotal = '镜像构建需要一个放置路径为 Containerfile 的输入产物。'

  const outputs = build ? [] : form.outputPaths.split('\n').map((line) => line.trim()).filter(Boolean)
  if (outputs.length > MAX_OUTPUTS) errors.outputPaths = `输出路径最多 ${MAX_OUTPUTS} 个。`
  else if (outputs.some((path) => !relativeWorkspacePath(path))) errors.outputPaths = '输出路径为 /workspace 下的相对路径，每行一个，不能以 / 开头或含 .. 。'
  if (!form.egressPolicy) errors.egressPolicy = '请选择出网策略。'
  if (Object.keys(errors).length > 0 || 'errors' in env) return { errors }

  return {
    spec: {
      class: form.taskClass,
      ...(build ? { imageName: form.imageName } : { imageId: form.imageId, argv, outputPaths: outputs }),
      env: env.env,
      cpu: form.cpu,
      memory: form.memory,
      timeoutSeconds: timeout,
      inputArtifacts: inputs.map((row) => ({ artifactId: row.artifactId.trim(), path: row.path.trim() })),
      nodeGroup: form.nodeGroup || null,
      egressPolicy: form.egressPolicy,
    },
  }
}

/** A project-owned task create request. */
export function taskCreateBody(projectId: string, clusterId: string, spec: TaskResourceSpec): CreateResource {
  return { projectId, clusterId, kind: 'task', owner: { projectId, ownerService: 'project', ownerId: projectId }, spec: { ...spec } }
}

/** The task spec of a listed resource, or null when the stored spec is not a task spec. */
export function taskSpecOf(resource: Resource): TaskResourceSpec | null {
  const spec = resource.spec
  if (!spec || typeof spec !== 'object' || Array.isArray(spec)) return null
  const candidate = spec as Partial<TaskResourceSpec>
  return typeof candidate.cpu === 'string' && typeof candidate.memory === 'string' && typeof candidate.timeoutSeconds === 'number' ? (candidate as TaskResourceSpec) : null
}

export function taskClassLabel(resource: Resource): string {
  return taskSpecOf(resource)?.class === 'build' ? '镜像构建' : '批任务'
}

/** Submitting, cancelling and deleting need owner or editor; viewers only read. */
export function canOperateTask(role: EffectiveProjectRole | null | undefined): boolean {
  return role === 'owner' || role === 'editor' || role === 'platform_admin'
}

const FINISHED_PHASES: Record<string, true> = { succeeded: true, failed: true, cancelled: true }

/**
 * A task that has finished (succeeded, failed or cancelled), or whose creation
 * failed, can be deleted; one being deleted or already deleted offers no action.
 */
export function taskDeletable(task: Pick<Resource, 'status' | 'observation'>): boolean {
  if (task.status === 'deleting' || task.status === 'deleted') return false
  return task.status === 'failed' || FINISHED_PHASES[task.observation?.phase ?? ''] === true
}

/** The task phase, or the deletion state once the task is being or has been deleted. */
export function taskStateLabel(task: Pick<Resource, 'status' | 'observation'>): string {
  if (task.status === 'deleting') return '删除中'
  if (task.status === 'deleted') return '已删除'
  return taskPhaseLabel(task.observation?.phase)
}

/**
 * What deleting a task removes. Resource deletes the Job and its Pods (and so
 * the logs) and refuses the delete while outputs are still being published;
 * published artifacts keep their own lifecycle (and still count as project
 * references), and a build's registered image stays.
 */
export const TASK_DELETE_DESCRIPTION = '任务及其日志将被删除，不能恢复。已发布的产物不随任务删除：保留期内仍可下载，也会阻止删除项目，需要时请在任务详情的产物列表中单独删除；镜像构建登记的项目镜像也会保留。'

/** A refused task delete; outputs still being published (`taskOutputs`) read as a wait-and-retry. */
export function taskDeleteFailure(error: unknown): DiagnosticViewModel {
  const failure = adminFailure(error, 'TASK_DELETE_FAILED', '删除任务失败。')
  if (!failure.references.some((violation) => violation.field === 'taskOutputs')) return failure.diagnostic
  return { ...failure.diagnostic, message: '任务产物仍在发布，请稍后再删除。', nextStep: '产物发布完成后（通常几秒到几分钟）再点击“删除任务”。', retryable: true }
}

/** Task form fields a `quota_exceeded` violation can name; `ephemeralStorage` and `gpu` have no form field and stay in the banner. */
const QUOTA_FIELDS: Record<string, TaskField> = { cpu: 'cpu', memory: 'memory', nodeGroup: 'nodeGroup' }

/** The form field a Resource task rejection is about, from its code, fixed detail texts and named violations. */
export function taskProblemField(code: string, detail: string, violations: readonly Violation[] = []): TaskField | null {
  switch (code) {
    case 'egress_unavailable':
      return 'egressPolicy'
    case 'quota_exceeded': {
      const named = violations.find((violation) => ['cpu', 'memory', 'ephemeralStorage', 'gpu', 'nodeGroup'].includes(violation.field))
      return named ? QUOTA_FIELDS[named.field] ?? null : 'cpu'
    }
    case 'capability_unavailable':
      if (/node group/i.test(detail)) return 'nodeGroup'
      return /build/i.test(detail) ? 'taskClass' : null
    case 'invalid_argument':
      if (/egress policy/i.test(detail)) return 'egressPolicy'
      return /image/i.test(detail) ? 'imageId' : null
    case 'not_found':
      return 'inputsTotal'
    default:
      return null
  }
}
