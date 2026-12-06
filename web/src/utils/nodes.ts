import type { AdminNode, GpuHolder, NodeGpu, NodeGpuMode, QuantityUsage } from '@labweaver/client-sdk'
import { parseQuantity } from '@/utils/quantity'
export const TIME_SLICE_REPLICAS = [2, 4, 8, 10, 16] as const
export const GPU_MODE_LABEL: Record<NodeGpuMode, string> = {
  exclusive: '独占',
  time_slice: '时间片',
  vm_passthrough: 'VM 直通',
}
const NODE_GROUP = /^[a-z0-9]([a-z0-9-]{0,30}[a-z0-9])?$/
export function nodeGroupError(value: string): string | null {
  return NODE_GROUP.test(value) ? null : '分组名为 1–32 个小写字母、数字或连字符，不能以连字符开头或结尾。'
}
export function gpuConfigLabel(config: string | null | undefined): string {
  if (config === 'exclusive') return '独占'
  const replicas = /^time-slice-(\d+)$/.exec(config ?? '')?.[1]
  return replicas ? `时间片 ×${replicas}` : config ?? '未设置'
}
export function gpuConfigValue(mode: 'exclusive' | 'time_slice', replicas: number): string {
  return mode === 'exclusive' ? 'exclusive' : `time-slice-${replicas}`
}
export function nodeAdminHere(nodes: readonly AdminNode[]): boolean {
  return nodes.some((node) => node.cpu.requested != null)
}
export function switchableGpus(node: AdminNode): NodeGpu[] {
  return node.gpu.filter((gpu) => gpu.mode !== 'vm_passthrough')
}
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
  fraction: number | null
}
export function usageView(usage: QuantityUsage): UsageView {
  const requested = parseQuantity(usage.requested)
  const allocatable = parseQuantity(usage.allocatable)
  const fraction = requested !== null && allocatable ? Math.min(requested / allocatable, 1) : null
  return { requested, allocatable, fraction }
}
