import { sha256 } from '@noble/hashes/sha2.js'
import { bytesToHex } from '@noble/hashes/utils.js'
import type { CapabilityState, Image, ImageKind, ImageSource, LxcCatalogEntry, UploadFormat } from '@labweaver/client-sdk'

export type ImageSourceKind = 'harbor' | 'upload' | 'lxc'

export const KIND_LABEL: Record<ImageKind, string> = { container: '容器镜像', vm_disk: 'VM 磁盘' }

export const UPLOAD_FORMATS: Record<ImageKind, { value: UploadFormat; label: string }[]> = {
  container: [
    { value: 'docker_archive', label: 'docker save 归档（.tar）' },
    { value: 'oci_archive', label: 'OCI 归档（.tar）' },
  ],
  vm_disk: [
    { value: 'qcow2', label: 'qcow2 磁盘' },
    { value: 'raw', label: 'raw 磁盘' },
  ],
}

export const STATUS_LABEL: Record<Image['status'], string> = {
  importing: '导入中',
  verifying: '验证中',
  ready: '可用',
  failed: '失败',
  disabled: '已停用',
}

export function statusTone(status: Image['status']): 'success' | 'running' | 'error' | 'neutral' {
  if (status === 'ready') return 'success'
  if (status === 'failed') return 'error'
  if (status === 'disabled') return 'neutral'
  return 'running'
}

export function sourceLabel(source: ImageSource): string {
  if ('harbor' in source) return `Harbor ${source.harbor.reference}`
  if ('upload' in source) return `上传（${source.upload.format}）`
  if ('lxc' in source) return `lxc-images ${source.lxc.product}${source.lxc.version ? ` @ ${source.lxc.version}` : ''}`
  return `内置 ${source.builtin.name}`
}

export interface CapabilityBadge {
  label: string
  ok: boolean
}

/** `lw-runtime selftest` facts as badges; absent until a container image has been verified. */
export function capabilityBadges(image: Image): CapabilityBadge[] {
  const caps = image.capabilities
  if (!caps) return []
  const state = (value: CapabilityState) => value === 'ok'
  return [
    { label: state(caps.sudo) ? 'sudo 可用' : 'sudo 不可用', ok: state(caps.sudo) },
    { label: state(caps.docker) ? 'Docker 可用' : 'Docker 不可用', ok: state(caps.docker) },
    { label: caps.shell === 'image' ? '镜像自带 bash' : '工具箱 bash', ok: true },
    { label: `用户 ${caps.user}（uid ${caps.uid}）`, ok: true },
  ]
}

export interface ImageWizardForm {
  kind: ImageKind
  source: ImageSourceKind
  name: string
  harborReference: string
  uploadFormat: UploadFormat
  file: Blob | null
  lxcProduct: LxcCatalogEntry | null
}

export type ImageWizardErrors = Partial<Record<'name' | 'harborReference' | 'file' | 'lxcProduct' | 'source', string>>

const HARBOR_REFERENCE = /^[^\s/@]+\/[a-z0-9._-]+(?:\/[a-z0-9._-]+)*@sha256:[0-9a-f]{64}$/

/** The checks the Resource service applies to a create request, so the wizard can point at the field. */
export function validateImageWizard(form: ImageWizardForm): ImageWizardErrors {
  const errors: ImageWizardErrors = {}
  const name = form.name.trim()
  // eslint-disable-next-line no-control-regex
  if (!name || [...name].length > 128 || /[\u0000-\u001f\u007f]/.test(name)) errors.name = '名称为 1–128 个可打印字符。'
  if (form.source === 'harbor') {
    if (form.kind !== 'container') errors.source = 'Harbor 来源只能登记容器镜像。'
    else if (!HARBOR_REFERENCE.test(form.harborReference.trim())) errors.harborReference = '引用格式为 <平台 Harbor 主机>/<仓库>@sha256:<64 位小写十六进制>。'
  } else if (form.source === 'upload') {
    if (!form.file) errors.file = '请选择要上传的文件。'
    else if (form.file.size === 0) errors.file = '文件为空。'
  } else if (!form.lxcProduct) {
    errors.lxcProduct = '请从目录中选择一个镜像。'
  }
  return errors
}

const HASH_CHUNK_BYTES = 8 * 1024 * 1024

/**
 * Lowercase hex SHA-256 of a file read in chunks, so multi-GiB disks never sit
 * in memory at once. The import verifies the uploaded object against it.
 */
export async function sha256File(file: Blob, onProgress: (percent: number) => void, signal?: AbortSignal): Promise<string> {
  const hasher = sha256.create()
  for (let offset = 0; offset < file.size; offset += HASH_CHUNK_BYTES) {
    if (signal?.aborted) throw new Error('上传已取消。')
    const chunk = await file.slice(offset, offset + HASH_CHUNK_BYTES).arrayBuffer()
    hasher.update(new Uint8Array(chunk))
    onProgress(Math.round((Math.min(offset + HASH_CHUNK_BYTES, file.size) / file.size) * 100))
  }
  return bytesToHex(hasher.digest())
}
