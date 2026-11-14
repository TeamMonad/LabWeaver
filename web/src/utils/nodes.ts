import type { AdminNode, GpuHolder, NodeGpu, NodeGpuMode, QuantityUsage } from '@labweaver/client-sdk'
import { parseQuantity } from '@/utils/quantity'

/** Time-slice replica counts the device-plugin ConfigMap pre-renders (`time-slice-N`). */
export const TIME_SLICE_REPLICAS = [2, 4, 8, 10, 16] as const

export const GPU_MODE_LABEL: Record<NodeGpuMode, string> = {
  exclusive: '独占',
  time_slice: '时间片',
  vm_passthrough: 'VM 直通',
}

const NODE_GROUP = /^[a-z0-9]([a-z0-9-]{0,30}[a-z0-9])?$/

/** The same rule the `lw-node-admin-labels` admission policy enforces on `labweaver.io/node-group`. */
export function nodeGroupError(value: string): string | null {
  return NODE_GROUP.test(value) ? null : '分组名为 1–32 个小写字母、数字或连字符，不能以连字符开头或结尾。'
}

export function gpuConfigLabel(config: string | null | undefined): string {
  if (config === 'exclusive') return '独占'
  const replicas = /^time-slice-(\d+)$/.exec(config ?? '')?.[1]
  return replicas ? `时间片 ×${replicas}` : config ?? '未设置'
}

/** `exclusive` or `time-slice-N` from the dialog choice. */
export function gpuConfigValue(mode: 'exclusive' | 'time_slice', replicas: number): string {
  return mode === 'exclusive' ? 'exclusive' : `time-slice-${replicas}`
}

/**
 * Whether this stage holds node administration. The Resource service lists Pods
 * cluster-wide only on the node-admin stage, so `requested` is present exactly
 * there; elsewhere the list is read-only.
 */
export function nodeAdminHere(nodes: readonly AdminNode[]): boolean {
  return nodes.some((node) => node.cpu.requested != null)
}

/** GPU rows a mode switch applies to; VM passthrough rows have a fixed mode. */
export function switchableGpus(node: AdminNode): NodeGpu[] {
  return node.gpu.filter((gpu) => gpu.mode !== 'vm_passthrough')
}

/**
 * Every Pod holding one of the node's device-plugin GPUs, or null when this
 * stage cannot see Pods. An empty list means no holder.
 */
export function gpuHolders(node: AdminNode): GpuHolder[] | null {
  const rows = switchableGpus(node)
  if (rows.some((gpu) => gpu.holders == null)) return null
  return rows.flatMap((gpu) => gpu.holders ?? [])
}

export function holderLabel(holder: GpuHolder): string {
  const stage = holder.stage ? `${holder.stage} · ` : ''
  const resource = holder.resourceId ? `（资源 ${holder.resourceId}）` : ''
  return `${stage}${holder.namespace}/${holder.pod}${resource}`
}

export interface UsageView {
  requested: number | null
  allocatable: number | null
  /** 0–1, or null when either side is unknown. */
  fraction: number | null
}

export function usageView(usage: QuantityUsage): UsageView {
  const requested = parseQuantity(usage.requested)
  const allocatable = parseQuantity(usage.allocatable)
  const fraction = requested !== null && allocatable ? Math.min(requested / allocatable, 1) : null
  return { requested, allocatable, fraction }
}
