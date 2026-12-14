import { existsSync } from 'node:fs'
import { readFile, writeFile, readdir } from 'node:fs/promises'
import { resolve, dirname, join } from 'node:path'
import ts from 'typescript'

const outputRoot = resolve(process.argv[2] ?? '../packages/client-sdk/src/generated')
const path = resolve(outputRoot, 'client/types.gen.ts')
const source = await readFile(path, 'utf8')

const pattern = /export type Options<\n  TData extends TDataShape = TDataShape,\n  ThrowOnError extends boolean = boolean,\n  TResponse = unknown,\n> = OmitKeys<RequestOptions<TResponse, ThrowOnError>, 'body' \| 'path' \| 'query' \| 'url'> &\n  \(\[TData\] extends \[never\] \? unknown : Omit<TData, 'url'>\);/

const replacement = `type BrowserRequestHeaders<T> = T extends Record<string, unknown>
  ? Omit<T, 'Origin' | 'X-CSRF-Token'> &
      Partial<Pick<T, Extract<keyof T, 'Origin' | 'X-CSRF-Token'>>>
  : T;

type BrowserRequestData<TData extends TDataShape> = [TData] extends [never]
  ? unknown
  : Omit<TData, 'url' | 'headers'> &
      ('headers' extends keyof TData
        ? { headers: BrowserRequestHeaders<NonNullable<TData['headers']>> }
        : unknown);

export type Options<
  TData extends TDataShape = TDataShape,
  ThrowOnError extends boolean = boolean,
  TResponse = unknown,
> = OmitKeys<RequestOptions<TResponse, ThrowOnError>, 'body' | 'path' | 'query' | 'url' | 'headers'> &
  Pick<RequestOptions<TResponse, ThrowOnError>, 'headers'> &
  BrowserRequestData<TData>;`

if (pattern.test(source)) {
  await writeFile(path, source.replace(pattern, replacement))
} else if (!source.includes('type BrowserRequestData<TData extends TDataShape>')) {
  throw new Error(`Generated client Options declaration was not found in ${path}`)
}

// Normalize the generator's bundler imports once, before TypeScript validates
// NodeNext resolution and emits both ESM JavaScript and declaration files.
async function normalizeImports(directory) {
  for (const entry of await readdir(directory, { withFileTypes: true })) {
    const file = join(directory, entry.name)
    if (entry.isDirectory()) await normalizeImports(file)
    else if (entry.name.endsWith('.ts')) {
      const source = await readFile(file, 'utf8')
      const normalized = source.replace(/(\bfrom\s*|\bimport\s*(?:\(\s*)?)['"](\.[^'"]+)['"]/g, (match, prefix, specifier) => {
        if (/\.(?:js|json)$/.test(specifier)) return match
        const target = resolve(dirname(file), specifier)
        if (existsSync(`${target}.ts`)) return `${prefix}'${specifier}.js'`
        if (existsSync(join(target, 'index.ts'))) return `${prefix}'${specifier}/index.js'`
        throw new Error(`Unresolved generated ESM import ${specifier} in ${file}`)
      })
      await writeFile(file, normalized)
    }
  }
}
await normalizeImports(outputRoot)

// Hey API 0.99 selects JSON and discards sibling response media types. Keep
// binary alternatives from the Rust OpenAPI catalog, without editing generated
// files by hand or changing the schemas' actual JSON wire representation.
const openapi = JSON.parse(await readFile(resolve(import.meta.dirname, '../../schemas/openapi/labweaver-public.v1.json'), 'utf8'))
const binaryOperations = []
for (const [route, methods] of Object.entries(openapi.paths)) {
  for (const operation of Object.values(methods)) {
    if (!operation?.operationId) continue
    const statuses = Object.entries(operation.responses ?? {})
      .filter(([status, response]) => /^2\d\d$/.test(status) && response.content?.['application/octet-stream'])
      .map(([status]) => status)
    if (!statuses.length) continue
    const hasView = operation.parameters?.some(parameter => parameter.in === 'query' && parameter.name === 'view')
    binaryOperations.push({ route, id: operation.operationId, statuses, hasView })
  }
}

function parseSource(name, text) {
  return ts.createSourceFile(name, text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS)
}
function applyEdits(text, edits) {
  for (const { start, end, replacement } of edits.sort((a, b) => b.start - a.start)) {
    text = text.slice(0, start) + replacement + text.slice(end)
  }
  return text
}
const typesPath = join(outputRoot, 'types.gen.ts')
const typesText = await readFile(typesPath, 'utf8')
const typesAst = parseSource(typesPath, typesText)
const typeEdits = []
for (const operation of binaryOperations) {
  const typeName = `${operation.id[0].toUpperCase()}${operation.id.slice(1)}Responses`
  const alias = typesAst.statements.find(node => ts.isTypeAliasDeclaration(node) && node.name.text === typeName)
  if (!alias || !ts.isTypeLiteralNode(alias.type)) throw new Error(`Binary response alias missing: ${typeName}`)
  for (const status of operation.statuses) {
    const member = alias.type.members.find(node => ts.isPropertySignature(node) && node.name.getText(typesAst).replace(/['"]/g, '') === status)
    if (!member?.type) throw new Error(`Binary response status missing: ${typeName}[${status}]`)
    if (!/\bBlob\b/.test(member.type.getText(typesAst))) {
      typeEdits.push({ start: member.type.getStart(typesAst), end: member.type.end, replacement: `Blob | ${member.type.getText(typesAst)}` })
    }
  }
}
await writeFile(typesPath, applyEdits(typesText, typeEdits))

const sdkPath = join(outputRoot, 'sdk.gen.ts')
const sdkText = await readFile(sdkPath, 'utf8')
const sdkAst = parseSource(sdkPath, sdkText)
const sdkEdits = []
for (const operation of binaryOperations) {
  let found = false
  function visit(node) {
    if (ts.isVariableDeclaration(node) && node.name.getText(sdkAst) === operation.id) {
      function patchOptions(child) {
        if (ts.isObjectLiteralExpression(child) && child.properties.some(property => ts.isPropertyAssignment(property) && property.name.getText(sdkAst) === 'url' && ts.isStringLiteral(property.initializer) && property.initializer.text === operation.route)) {
          const property = child.properties.find(property => ts.isPropertyAssignment(property) && property.name.getText(sdkAst) === 'responseType')
          const expression = operation.hasView ? "options?.query?.view === 'content' ? 'blob' : 'json'" : "'blob'"
          sdkEdits.push(property
            ? { start: property.initializer.getStart(sdkAst), end: property.initializer.end, replacement: expression }
            : { start: child.getStart(sdkAst) + 1, end: child.getStart(sdkAst) + 1, replacement: `\n    responseType: ${expression},` })
          found = true
          return
        }
        ts.forEachChild(child, patchOptions)
      }
      ts.forEachChild(node, patchOptions)
      return
    }
    ts.forEachChild(node, visit)
  }
  visit(sdkAst)
  if (!found) throw new Error(`Binary SDK request missing: ${operation.id}`)
}
await writeFile(sdkPath, applyEdits(sdkText, sdkEdits))

// Expand single-line generated barrel exports so diffs, editors, and grep never hit a 28KB+ line.
const indexPath = join(outputRoot, 'index.ts')
if (existsSync(indexPath)) {
  const indexText = await readFile(indexPath, 'utf8')
  const formattedIndex = indexText.replace(
    /^(export(?:\s+type)?\s*)\{([^}\n]+)\}(\s*from\s+['"][^'"]+['"];?)$/gm,
    (_m, prefix, names, suffix) => {
      const items = names
        .split(',')
        .map((item) => item.trim())
        .filter(Boolean)
      return `${prefix}{\n  ${items.join(',\n  ')},\n}${suffix}`
    },
  )
  if (formattedIndex !== indexText) await writeFile(indexPath, formattedIndex)
}
