// Regenerates the generated block of docs/usage/api.md from the public OpenAPI
// document. Run via `pnpm --dir web docs:api` (or `npm run docs:api` in web/).
//
// The block between the `<!-- generated:api -->` markers holds the authentication
// schemes, the error format and the endpoint table grouped by tag; everything
// outside the markers is hand-written and preserved. The build renders the
// chapter through web/vite-plugin-manual.ts, which strips the markers.
import { readFileSync, writeFileSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../..')
const SCHEMA_PATH = resolve(ROOT, 'schemas/openapi/labweaver-public.v1.json')
const DOC_PATH = resolve(ROOT, 'docs/usage/api.md')
const OPEN = '<!-- generated:api -->'
const CLOSE = '<!-- /generated:api -->'

const HEADER = `# API 说明

LabWeaver 门户、CLI 与脚本都通过 \`/api/v1\` 下的公开 HTTP API 工作。本页由仓库内的
OpenAPI 3.1 文档 \`schemas/openapi/labweaver-public.v1.json\` 生成：在 \`web/\` 目录运行
\`npm run docs:api\` 重新生成端点列表，随代码一起提交。所有写操作都要求 \`Idempotency-Key\`
请求头；同一 key 重复提交返回同一结果，不会重复执行。
`

const TAG_ORDER = ['Supervisor', 'Resource', 'Sandbox', 'Experiment', 'Gateway']

function cell(value) {
  return String(value ?? '').replace(/\|/g, '\\|').replace(/\s+/g, ' ').trim()
}

function summaryOf(operation) {
  if (operation.summary) return operation.summary
  const description = String(operation.description ?? '').trim()
  if (!description) return '—'
  const first = description.split(/\n+/)[0].trim()
  return first.length > 160 ? first.slice(0, 157) + '…' : first
}

function authSection(document) {
  const schemes = document.components?.securitySchemes ?? {}
  const rows = []
  for (const [name, scheme] of Object.entries(schemes)) {
    if (scheme.type === 'apiKey' && scheme.in === 'cookie') {
      rows.push(`| \`${name}\` | 门户浏览器会话 cookie（\`${scheme.name}\`），门户登录流程签发 |`)
    } else if (scheme.scheme === 'bearer') {
      rows.push(`| \`${name}\` | ${scheme.bearerFormat === 'JWT' ? 'Bearer JWT' : 'Bearer 凭据'}，经 \`Authorization: Bearer <token>\` 提交 |`)
    } else {
      rows.push(`| \`${name}\` | ${scheme.type} |`)
    }
  }
  return [
    '## 认证方式',
    '',
    '每个端点声明它接受的认证方式（OpenAPI 的 `security` 字段）：',
    '',
    '| 方案 | 说明 |',
    '| --- | --- |',
    ...rows,
    '',
    '门户页面使用会话 cookie；CLI（`lw`）与脚本使用个人访问令牌（Bearer）。服务间调用使用',
    '服务 JWT，不经过公网入口。',
  ].join('\n')
}

function errorSection(document) {
  const problem = document.components?.responses?.Problem
  const ref = problem?.content?.['application/problem+json']?.schema?.$ref ?? ''
  const name = ref.split('/').pop()
  const schema = document.components?.schemas?.[name]
  const required = new Set(schema?.required ?? [])
  const rows = Object.entries(schema?.properties ?? {}).map(([field, spec]) => {
    const kind = Array.isArray(spec.type) ? spec.type.filter((t) => t !== 'null').join('/') : spec.type
    const note = field === 'diagnosticCode' ? '稳定的平台诊断码，页面据此链接手册锚点'
      : field === 'requestId' ? '本次请求的标识，报障时提供'
      : field === 'retryable' ? '是否可安全重试'
      : field === 'violations' ? '逐字段的校验失败列表'
      : field === 'traceId' ? '分布式追踪标识（可选）'
      : ''
    return `| \`${field}\` | ${kind ?? '—'} | ${required.has(field) ? '总是' : '可能'} | ${note} |`
  })
  return [
    '## 错误格式',
    '',
    '所有错误都是 `application/problem+json`（RFC 9457），模式为',
    `\`${name || 'ProblemDetails'}\`：`,
    '',
    '| 字段 | 类型 | 出现 | 说明 |',
    '| --- | --- | --- | --- |',
    ...rows,
    '',
    'HTTP 状态码表达大类（400 请求无效、401 未认证、403 无权限、404 不存在或不可见、',
    '409 冲突、422 校验失败、503 依赖不可用），`diagnosticCode` 表达确切原因。',
  ].join('\n')
}

function endpointSection(document) {
  const byTag = new Map()
  for (const [path, item] of Object.entries(document.paths ?? {})) {
    for (const [method, operation] of Object.entries(item)) {
      if (!operation || typeof operation !== 'object' || !['get', 'post', 'put', 'patch', 'delete'].includes(method)) continue
      for (const tag of operation.tags ?? ['(未标记)']) {
        if (!byTag.has(tag)) byTag.set(tag, [])
        byTag.get(tag).push({ method: method.toUpperCase(), path, operation })
      }
    }
  }
  const tags = [...byTag.keys()].sort((a, b) => {
    const ia = TAG_ORDER.indexOf(a)
    const ib = TAG_ORDER.indexOf(b)
    if (ia !== -1 || ib !== -1) return (ia === -1 ? TAG_ORDER.length : ia) - (ib === -1 ? TAG_ORDER.length : ib)
    return a.localeCompare(b)
  })
  const lines = ['## 端点列表', '', `共 ${byTag.size ? [...byTag.values()].reduce((n, ops) => n + ops.length, 0) : 0} 个端点，按服务标签分组。`]
  for (const tag of tags) {
    const operations = byTag.get(tag)
    lines.push('', `### ${tag}（${operations.length}）`, '', '| 方法 | 路径 | 操作 | 说明 |', '| --- | --- | --- | --- |')
    for (const entry of operations) {
      lines.push(`| ${entry.method} | \`${cell(entry.path)}\` | \`${cell(entry.operation.operationId ?? '')}\` | ${cell(summaryOf(entry.operation))} |`)
    }
  }
  return lines.join('\n')
}

function generatedBlock(document) {
  return [OPEN, '', authSection(document), '', errorSection(document), '', endpointSection(document), '', CLOSE].join('\n')
}

function main() {
  const document = JSON.parse(readFileSync(SCHEMA_PATH, 'utf8'))
  if (document.openapi !== '3.1.0' || !document.paths) {
    throw new Error(SCHEMA_PATH + ' is not an OpenAPI 3.1 document with paths')
  }
  const block = generatedBlock(document)
  let existing = null
  try {
    existing = readFileSync(DOC_PATH, 'utf8')
  } catch {
    existing = null
  }
  let output
  if (existing === null) {
    output = HEADER.trimEnd() + '\n\n' + block + '\n'
  } else {
    const start = existing.indexOf(OPEN)
    const end = existing.indexOf(CLOSE)
    if (start === -1 || end === -1 || end < start) {
      output = existing.trimEnd() + '\n\n' + block
    } else {
      output = existing.slice(0, start) + block + existing.slice(end + CLOSE.length).replace(/^\n*/, '')
    }
  }
  writeFileSync(DOC_PATH, output.endsWith('\n') ? output : output + '\n')
  const count = Object.values(document.paths).reduce(
    (n, item) => n + Object.keys(item).filter((m) => ['get', 'post', 'put', 'patch', 'delete'].includes(m)).length, 0)
  console.log(`generated ${DOC_PATH} from ${SCHEMA_PATH} (${count} operations)`)
}

main()
