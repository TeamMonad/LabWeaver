import type { CreateResource, LinkSpec, NetworkResourceSpec, Resource, SubnetSpec } from '@labweaver/client-sdk'
import { ipv4Number, maskOf } from '@/utils/egress'

/**
 * Ranges a project subnet may never use: loopback, link-local and the cluster
 * Pod/Service pools (`10.0.0.0/8` covers both), plus the pool links draw their
 * /29 from. Node networks are deployment configuration known only to the
 * server, which answers `invalid_argument` for protected ranges and
 * `conflict` for overlaps.
 */
const PROTECTED_CIDRS = ['0.0.0.0/8', '10.0.0.0/8', '127.0.0.0/8', '169.254.0.0/16', '192.168.252.0/22', '224.0.0.0/4', '240.0.0.0/4']

export const SUBNET_PLACEHOLDER = '192.168.100.0/24'

interface Ipv4Cidr {
  first: number
  last: number
}

function parseCidr(text: string): Ipv4Cidr | null {
  const [ip, prefixText, ...rest] = text.split('/')
  const address = ipv4Number(ip ?? '')
  const prefix = /^\d{1,2}$/.test(prefixText ?? '') ? Number(prefixText) : NaN
  if (address === null || rest.length > 0 || !(prefix >= 0 && prefix <= 32)) return null
  const mask = maskOf(prefix)
  if (((address & mask) >>> 0) !== address) return null
  return { first: address, last: (address | (~mask >>> 0)) >>> 0 }
}

function overlaps(a: Ipv4Cidr, b: Ipv4Cidr): boolean {
  return a.first <= b.last && b.first <= a.last
}

/** Error text for a subnet CIDR, or null when it is a usable IPv4 network outside protected ranges. */
export function subnetCidrError(text: string): string | null {
  const [ip, prefixText] = text.split('/')
  if (ipv4Number(ip ?? '') === null || !/^\d{1,2}$/.test(prefixText ?? '') || Number(prefixText) > 32) return `网段格式为 IPv4 CIDR，例如 ${SUBNET_PLACEHOLDER}。`
  const cidr = parseCidr(text)
  if (!cidr) return '网段地址必须是网络号（主机位全为 0）。'
  if (cidr.last - cidr.first < 3) return '网段太小，前缀最长为 /30。'
  if (PROTECTED_CIDRS.some((reserved) => overlaps(cidr, parseCidr(reserved) as Ipv4Cidr))) return '该网段与集群、节点、链路或保留地址重叠，请改用 192.168.0.0/16 中的其他网段（192.168.252.0/22 留给链路）或 172.16.0.0/12。'
  return null
}

/** Error text for an address that must be a usable host address of `cidr`; null when it is. */
function hostError(ip: string, cidr: Ipv4Cidr | null, label: string): string | null {
  const address = ipv4Number(ip)
  if (address === null) return `${label}为 IPv4 地址，例如 192.168.100.1。`
  if (cidr && (address <= cidr.first || address >= cidr.last)) return `${label}必须是该网段内可用的主机地址（不能是网络号或广播地址）。`
  return null
}

export interface RouteRow {
  /** Stable key for list rendering; never sent. */
  key: number
  destination: string
  gateway: string
}

export interface SubnetForm {
  cidr: string
  gateway: string
  /** Comma, space or newline separated DNS server addresses. */
  dns: string
  routes: RouteRow[]
}

export interface SubnetErrors {
  cidr?: string
  gateway?: string
  dns?: string
  routes?: Record<number, string>
}

let nextRouteKey = 1

export function routeRow(destination = '', gateway = ''): RouteRow {
  return { key: nextRouteKey++, destination, gateway }
}

export function emptySubnetForm(): SubnetForm {
  return { cidr: '', gateway: '', dns: '', routes: [] }
}

/** The checks `attached_network::compile` applies to one subnet; overlaps with other networks are the server's. */
export function validateSubnetForm(form: SubnetForm): { spec: { subnet: SubnetSpec } } | { errors: SubnetErrors } {
  const errors: SubnetErrors = {}
  const cidrError = subnetCidrError(form.cidr)
  if (cidrError) errors.cidr = cidrError
  const cidr = cidrError ? null : parseCidr(form.cidr)
  const gateway = form.gateway.trim()
  const gatewayError = gateway ? hostError(gateway, cidr, '网关') : null
  if (gatewayError) errors.gateway = gatewayError
  const dns = form.dns.split(/[\s,，]+/).filter(Boolean)
  const badDns = dns.find((ip) => ipv4Number(ip) === null)
  if (badDns) errors.dns = `DNS 服务器 ${badDns} 不是 IPv4 地址。`
  const routeErrors: Record<number, string> = {}
  const effectiveGateway = gateway || (cidr ? cidr.first + 1 : null)
  for (const row of form.routes) {
    if (!row.destination.trim() && !row.gateway.trim()) continue
    const destination = parseCidr(row.destination.trim())
    if (!destination) routeErrors[row.key] = '目的网段为 IPv4 CIDR，例如 192.168.200.0/24。'
    else if (destination.first === 0 && destination.last === 0xffffffff) routeErrors[row.key] = '不能添加默认路由；默认路由始终走 Pod 网络。'
    else if (PROTECTED_CIDRS.some((reserved) => overlaps(destination, parseCidr(reserved) as Ipv4Cidr))) routeErrors[row.key] = '目的网段不能与集群、节点或保留地址重叠。'
    else {
      const hop = row.gateway.trim()
      const hopError = hostError(hop, cidr, '下一跳')
      const hopNumber = ipv4Number(hop)
      if (hopError) routeErrors[row.key] = hopError
      else if (hopNumber === (typeof effectiveGateway === 'number' ? effectiveGateway : ipv4Number(effectiveGateway ?? ''))) routeErrors[row.key] = '下一跳不能是子网网关本身，应为子网内承担转发的机器地址。'
    }
  }
  if (Object.keys(routeErrors).length > 0) errors.routes = routeErrors
  if (Object.keys(errors).length > 0) return { errors }
  const routes = form.routes
    .filter((row) => row.destination.trim() || row.gateway.trim())
    .map((row) => ({ destination: row.destination.trim(), gateway: row.gateway.trim() }))
  return { spec: { subnet: { cidr: form.cidr, ...(gateway ? { gateway } : {}), dns, routes } } }
}

/** The form field a Resource subnet rejection is about, from its code and fixed detail texts. */
export function subnetProblemField(code: string, detail: string): keyof SubnetErrors | null {
  if (code === 'conflict') return /overlap/i.test(detail) ? 'cidr' : null
  if (code !== 'invalid_argument') return null
  if (/gateway/i.test(detail)) return 'gateway'
  if (/route/i.test(detail)) return 'routes'
  if (/IP address/i.test(detail)) return 'dns'
  return /subnet|CIDR|prefix/i.test(detail) ? 'cidr' : null
}

/** Same rule as `networks::valid_interface_name`. */
export function interfaceNameError(name: string): string | null {
  if (name === 'eth0') return 'eth0 是 Pod 网络的网卡名，不能使用。'
  return /^[a-z0-9]([a-z0-9-]{0,13}[a-z0-9])?$/.test(name) ? null : '网卡名为 1–15 个小写字母、数字或连字符，不能以连字符开头或结尾。'
}

/** A project-owned network create request in `clusterId`. */
export function networkCreateBody(projectId: string, clusterId: string, spec: NetworkResourceSpec): CreateResource {
  return { projectId, clusterId, kind: 'network', owner: { projectId, ownerService: 'project', ownerId: projectId }, spec: { ...spec } }
}

export function subnetOf(resource: Resource): SubnetSpec | null {
  const spec = resource.spec as Partial<{ subnet: SubnetSpec }> | null
  return spec && typeof spec === 'object' && !Array.isArray(spec) && spec.subnet && typeof spec.subnet.cidr === 'string' ? spec.subnet : null
}

export function linkOf(resource: Resource): LinkSpec | null {
  const spec = resource.spec as Partial<{ link: LinkSpec }> | null
  return spec && typeof spec === 'object' && !Array.isArray(spec) && Array.isArray(spec.link?.endpoints) && spec.link.endpoints.length === 2 ? spec.link : null
}

/** Ready subnet networks a container or VM may attach to; links attach their endpoints themselves. */
export function attachableSubnets(networks: readonly Resource[]): Resource[] {
  return networks.filter((network) => network.status === 'ready' && subnetOf(network) !== null)
}

/** A network being or already deleted offers no delete. */
export function networkDeletable(network: Pick<Resource, 'status'>): boolean {
  return network.status !== 'deleting' && network.status !== 'deleted'
}

/** Resource IDs a `network_in_use` detail names (“Stop or delete the attached resources first: <id>, <id>”). */
export function networkInUseIds(detail: string): string[] {
  return detail.match(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gi) ?? []
}

/** Interface names already taken on a compute resource: its spec interfaces, `eth0`, `default` for a VM without interfaces, and its links. */
export function interfacesInUse(resource: Resource, links: readonly Resource[]): Set<string> {
  const spec = resource.spec as { interfaces?: { name?: unknown }[] } | null
  const names = new Set<string>(['eth0'])
  for (const item of Array.isArray(spec?.interfaces) ? spec.interfaces : []) if (typeof item.name === 'string') names.add(item.name)
  if (resource.kind === 'vm' && names.size === 1) names.add('default')
  for (const link of links) {
    if (link.status === 'deleted' || link.status === 'failed') continue
    for (const endpoint of linkOf(link)?.endpoints ?? []) if (endpoint.resourceId === resource.resourceId) names.add(endpoint.interfaceName)
  }
  return names
}

/** The first free `link<N>` name on a resource. */
export function suggestInterfaceName(taken: ReadonlySet<string>): string {
  for (let index = 1; ; index += 1) if (!taken.has(`link${index}`)) return `link${index}`
}

export interface LinkDraft {
  endpoints: [{ resourceId: string; interfaceName: string }, { resourceId: string; interfaceName: string }]
}

export interface LinkDiffEntry {
  resourceId: string
  kind: Resource['kind']
  interfaceName: string
  /** The endpoint runs now: the interface appears only after stopping and starting it. */
  running: boolean
}

/** What a new link changes: one new interface per endpoint, each applied on that resource's next start. */
export function linkDiff(draft: LinkDraft, compute: readonly Resource[]): LinkDiffEntry[] {
  return draft.endpoints.map((endpoint) => {
    const resource = compute.find((candidate) => candidate.resourceId === endpoint.resourceId)
    return { resourceId: endpoint.resourceId, kind: resource?.kind ?? 'container', interfaceName: endpoint.interfaceName, running: resource?.status === 'ready' || resource?.status === 'creating' }
  })
}

/** Error texts for the two interface names of a link draft, by endpoint index. */
export function linkDraftErrors(draft: LinkDraft, compute: readonly Resource[], links: readonly Resource[]): [string | null, string | null] {
  return draft.endpoints.map((endpoint) => {
    const shape = interfaceNameError(endpoint.interfaceName)
    if (shape) return shape
    const resource = compute.find((candidate) => candidate.resourceId === endpoint.resourceId)
    return resource && interfacesInUse(resource, links).has(endpoint.interfaceName) ? `该资源上已有网卡 ${endpoint.interfaceName}，请换一个名字。` : null
  }) as [string | null, string | null]
}

export type TopologyNodeKind = 'container' | 'vm' | 'subnet'

export interface TopologyNode {
  id: string
  kind: TopologyNodeKind
  label: string
  status: Resource['status']
  position: { x: number; y: number }
}

export interface TopologyEdge {
  /** Link network resource ID, or `attach:<compute>:<subnet>` for a subnet attachment. */
  id: string
  source: string
  target: string
  kind: 'link' | 'attachment'
  label: string
  /** The link network resource; absent for attachments, which belong to the compute spec. */
  networkId?: string
}

export interface Topology {
  nodes: TopologyNode[]
  edges: TopologyEdge[]
}

const COLUMN_WIDTH = 220
const ROW_HEIGHT = 180

/** Compute resources on the first row, subnets on the second; links and subnet attachments as edges. */
export function buildTopology(compute: readonly Resource[], networks: readonly Resource[], shortId: (id: string) => string): Topology {
  const live = (resource: Resource) => resource.status !== 'deleted'
  const machines = compute.filter(live)
  const subnets = networks.filter((network) => live(network) && subnetOf(network))
  const nodes: TopologyNode[] = [
    ...machines.map((resource, index) => ({
      id: resource.resourceId,
      kind: resource.kind === 'vm' ? 'vm' as const : 'container' as const,
      label: `${resource.kind === 'vm' ? 'VM' : '容器'} ${shortId(resource.resourceId)}`,
      status: resource.status,
      position: { x: index * COLUMN_WIDTH, y: 0 },
    })),
    ...subnets.map((network, index) => ({
      id: network.resourceId,
      kind: 'subnet' as const,
      label: `子网 ${subnetOf(network)?.cidr ?? ''}`,
      status: network.status,
      position: { x: index * COLUMN_WIDTH, y: ROW_HEIGHT },
    })),
  ]
  const present = new Set(nodes.map((node) => node.id))
  const edges: TopologyEdge[] = []
  for (const network of networks.filter(live)) {
    const link = linkOf(network)
    if (!link) continue
    const [a, b] = link.endpoints
    if (!present.has(a.resourceId) || !present.has(b.resourceId)) continue
    edges.push({ id: network.resourceId, source: a.resourceId, target: b.resourceId, kind: 'link', label: `${a.interfaceName} ↔ ${b.interfaceName}`, networkId: network.resourceId })
  }
  for (const resource of machines) {
    const spec = resource.spec as { interfaces?: { name?: string; networkId?: string | null }[] } | null
    for (const item of Array.isArray(spec?.interfaces) ? spec.interfaces : []) {
      if (!item.networkId || !present.has(item.networkId)) continue
      edges.push({ id: `attach:${resource.resourceId}:${item.networkId}`, source: resource.resourceId, target: item.networkId, kind: 'attachment', label: item.name ?? '' })
    }
  }
  return { nodes, edges }
}

/** Only two different containers/VMs can be joined by drawing: subnets are attached in the container or VM form. */
export function connectableEndpoints(topology: Topology, source: string, target: string): boolean {
  const kind = (id: string) => topology.nodes.find((node) => node.id === id)?.kind
  const a = kind(source)
  const b = kind(target)
  return source !== target && (a === 'container' || a === 'vm') && (b === 'container' || b === 'vm')
}
