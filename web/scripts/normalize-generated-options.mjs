import { existsSync } from 'node:fs'
import { readFile, writeFile, readdir } from 'node:fs/promises'
import { resolve, dirname, join } from 'node:path'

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
