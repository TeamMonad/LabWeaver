import type { CreateEgressPolicy, EgressMode, EgressPolicy, EgressRule, UpdateEgressPolicy } from '@labweaver/client-sdk'

export const MODE_LABEL: Record<EgressMode, string> = {
  public: '公网（按端口放行）',
  allowlist: '白名单（按域名或网段放行）',
  none: '禁止出网',
}

const MAX_RULES = 64
const MAX_PORTS = 64

export interface RuleRow {
  /** Stable key for list rendering; never sent. */
  key: number
  kind: 'fqdn' | 'cidr'
  value: string
  ports: string
}

export interface PolicyForm {
  name: string
  description: string
  mode: EgressMode
  tcpPorts: string
  rules: RuleRow[]
}

export interface PolicyErrors {
  name?: string
  tcpPorts?: string
  rules?: string
  /** Per rule row, keyed by `RuleRow.key`. */
  rows: Record<number, { value?: string; ports?: string }>
}

let nextKey = 1

export function ruleRow(kind: RuleRow['kind'] = 'fqdn', value = '', ports = '443'): RuleRow {
  return { key: nextKey++, kind, value, ports }
}

export function emptyPolicyForm(): PolicyForm {
  return { name: '', description: '', mode: 'public', tcpPorts: '80, 443', rules: [ruleRow()] }
}

export function policyToForm(policy: EgressPolicy): PolicyForm {
  return {
    name: policy.name,
    description: policy.description,
    mode: policy.mode,
    tcpPorts: policy.tcpPorts.join(', '),
    rules: policy.rules.length > 0
      ? policy.rules.map((rule) => ruleRow(rule.cidr ? 'cidr' : 'fqdn', rule.cidr ?? rule.fqdn ?? '', rule.ports.join(', ')))
      : [ruleRow()],
  }
}

/** Same rule as `profile::valid_dns_label`. */
export function validDnsLabel(value: string): boolean {
  return /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/.test(value)
}

/** Same rule as the Resource service: lowercase DNS name with at least one dot, optional leading `*.`. */
export function validFqdn(value: string): boolean {
  const host = value.startsWith('*.') ? value.slice(2) : value
  return host.length > 0
    && host.length <= 253
    && host.includes('.')
    && host.split('.').every((label) => /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/.test(label))
}

/**
 * The fixed part of the Resource service's excluded ranges (`network::excluded_cidrs`).
 * The cluster-derived part (Pod, Service and node networks) is only known to the
 * server, which answers `cidr_excluded` for it.
 */
const RESERVED_CIDRS = ['0.0.0.0/8', '10.0.0.0/8', '100.64.0.0/10', '127.0.0.0/8', '169.254.0.0/16', '172.16.0.0/12', '192.168.0.0/16', '224.0.0.0/4', '240.0.0.0/4']

/** A dotted-quad IPv4 address as an unsigned number, or null when malformed. */
export function ipv4Number(ip: string): number | null {
  const parts = ip.split('.')
  if (parts.length !== 4 || parts.some((part) => !/^\d{1,3}$/.test(part) || Number(part) > 255)) return null
  return parts.reduce((value, part) => value * 256 + Number(part), 0)
}

/** The IPv4 netmask of a prefix length as an unsigned number. */
export function maskOf(prefix: number): number {
  return prefix === 0 ? 0 : (0xffffffff << (32 - prefix)) >>> 0
}

/** Error text for an allowlist CIDR, or null when it is a canonical public IPv4 network. */
export function cidrError(value: string): string | null {
  const [ip, prefixText, ...rest] = value.split('/')
  const address = ipv4Number(ip ?? '')
  const prefix = /^\d{1,2}$/.test(prefixText ?? '') ? Number(prefixText) : NaN
  if (address === null || rest.length > 0 || !(prefix >= 0 && prefix <= 32)) return '网段格式为 IPv4 CIDR，例如 151.101.0.0/16。'
  if (((address & maskOf(prefix)) >>> 0) !== address) return '网段地址必须是网络号（主机位全为 0）。'
  const overlapsReserved = RESERVED_CIDRS.some((reserved) => {
    const [base, size] = reserved.split('/')
    const mask = maskOf(Math.min(Number(size), prefix))
    return ((Number(ipv4Number(base)) & mask) >>> 0) === ((address & mask) >>> 0)
  })
  return overlapsReserved ? '只能放行公网地址；该网段与内网、回环或保留地址重叠。' : null
}

/** Ports from a comma or space separated list, or an error text. */
export function parsePorts(text: string): number[] | string {
  const items = text.split(/[\s,，]+/).filter(Boolean)
  if (items.length === 0) return '至少填写一个端口。'
  if (items.length > MAX_PORTS) return `端口最多 ${MAX_PORTS} 个。`
  const ports: number[] = []
  for (const item of items) {
    const port = /^\d{1,5}$/.test(item) ? Number(item) : NaN
    if (!(port >= 1 && port <= 65535)) return `端口“${item}”无效，应为 1–65535。`
    if (!ports.includes(port)) ports.push(port)
  }
  return ports.sort((a, b) => a - b)
}

export type PolicyBody = Required<Pick<CreateEgressPolicy, 'description' | 'mode' | 'rules' | 'tcpPorts'>>

/** Client-side checks matching `egress::validate`; the server still decides (`cidr_excluded` included). */
export function validatePolicyForm(form: PolicyForm, creating: boolean): { body: PolicyBody } | { errors: PolicyErrors } {
  const errors: PolicyErrors = { rows: {} }
  if (creating && !validDnsLabel(form.name)) errors.name = '名称为 1–63 个小写字母、数字或连字符，不能以连字符开头或结尾。'
  let tcpPorts: number[] = []
  const rules: EgressRule[] = []
  if (form.mode === 'public') {
    const ports = parsePorts(form.tcpPorts)
    if (typeof ports === 'string') errors.tcpPorts = ports
    else tcpPorts = ports
  } else if (form.mode === 'allowlist') {
    if (form.rules.length === 0) errors.rules = '白名单至少需要一条规则。'
    if (form.rules.length > MAX_RULES) errors.rules = `规则最多 ${MAX_RULES} 条。`
    for (const row of form.rules) {
      const rowErrors: { value?: string; ports?: string } = {}
      const value = row.value.trim()
      if (row.kind === 'fqdn' && !validFqdn(value)) rowErrors.value = '域名须为小写，至少含一个点，例如 pypi.org 或 *.github.com。'
      if (row.kind === 'cidr') {
        const error = cidrError(value)
        if (error) rowErrors.value = error
      }
      const ports = parsePorts(row.ports)
      if (typeof ports === 'string') rowErrors.ports = ports
      if (rowErrors.value || rowErrors.ports) errors.rows[row.key] = rowErrors
      else rules.push(row.kind === 'fqdn' ? { fqdn: value, ports: ports as number[] } : { cidr: value, ports: ports as number[] })
    }
  }
  if (errors.name || errors.tcpPorts || errors.rules || Object.keys(errors.rows).length > 0) return { errors }
  return { body: { description: form.description.trim(), mode: form.mode, rules, tcpPorts } }
}

/** Only the fields that changed, so a PATCH never rewrites content another admin did not touch. */
export function policyPatch(policy: EgressPolicy, body: PolicyBody): UpdateEgressPolicy {
  const patch: UpdateEgressPolicy = {}
  if (body.description !== policy.description) patch.description = body.description
  if (body.mode !== policy.mode) patch.mode = body.mode
  if (JSON.stringify(body.tcpPorts) !== JSON.stringify(policy.tcpPorts)) patch.tcpPorts = body.tcpPorts
  const normalized = (rules: EgressRule[]) => JSON.stringify(rules.map((rule) => [rule.fqdn ?? null, rule.cidr ?? null, rule.ports]))
  if (normalized(body.rules) !== normalized(policy.rules)) patch.rules = body.rules
  return patch
}

/** The rule row a `cidr_excluded` detail ("<cidr> overlaps a platform-excluded range") names. */
export function excludedRowKey(form: PolicyForm, detail: string): number | null {
  const cidr = detail.split(/\s/, 1)[0]
  return form.rules.find((row) => row.kind === 'cidr' && row.value.trim() === cidr)?.key ?? null
}

export function policySummary(policy: EgressPolicy): string {
  if (policy.mode === 'public') return `TCP ${policy.tcpPorts.join(', ')}`
  if (policy.mode === 'none') return '仅 DNS 与平台端点'
  return policy.rules.map((rule) => `${rule.fqdn ?? rule.cidr}:${rule.ports.join('/')}`).join('；')
}
