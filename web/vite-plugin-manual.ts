import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import MarkdownIt from 'markdown-it'
import type { Plugin } from 'vite'

/**
 * Renders the user manual (`docs/usage/<chapter>.md`, trusted repository
 * text) to HTML at build time and serves it as `virtual:labweaver-manual`.
 *
 * Headings get stable anchors: an explicit trailing `{#anchor}` wins (used for
 * the sections error messages link to), otherwise the heading text itself is
 * the anchor. Links between chapters (`teacher.md#项目`) become portal routes
 * (`/help/teacher#项目`). Raw HTML in the Markdown is not passed through.
 */
export const MANUAL_CHAPTERS = ['student', 'teacher', 'research', 'admin', 'api'] as const

/** Generation markers of `docs/usage/api.md`; the block content stays, the markers do not render. */
const GENERATED_MARKERS = /\s*<!--\s*\/?generated:api\s*-->\s*/g
const VIRTUAL_ID = 'virtual:labweaver-manual'
const RESOLVED_ID = `\0${VIRTUAL_ID}`
const EXPLICIT_ANCHOR = /\s*\{#([A-Za-z0-9_-]+)\}\s*$/

export interface ManualHeading {
  id: string
  level: number
  text: string
}

export interface ManualChapter {
  id: string
  title: string
  html: string
  headings: ManualHeading[]
}

/** Anchor of a heading without an explicit one: its text, lowercased, punctuation dropped, spaces as `-`. */
export function headingAnchor(text: string): string {
  return text.trim().toLowerCase().replace(/[^\p{L}\p{N}\s_-]/gu, '').replace(/\s+/g, '-')
}

function chapterHref(href: string): string {
  const match = /^([a-z]+)\.md(#.*)?$/.exec(href)
  if (!match || !(MANUAL_CHAPTERS as readonly string[]).includes(match[1])) return href
  return `/help/${match[1]}${match[2] ?? ''}`
}

export function renderChapter(id: string, source: string): ManualChapter {
  const md = new MarkdownIt({ html: false, linkify: false, typographer: false })
  const tokens = md.parse(source, {})
  const headings: ManualHeading[] = []
  const used = new Map<string, number>()
  let title = id
  tokens.forEach((token, index) => {
    if (token.type === 'inline') {
      for (const child of token.children ?? []) {
        if (child.type === 'link_open') child.attrSet('href', chapterHref(String(child.attrGet('href') ?? '')))
      }
    }
    if (token.type !== 'heading_open') return
    const inline = tokens[index + 1]
    const children = inline.children ?? []
    const last = children[children.length - 1]
    let explicit: string | undefined
    if (last?.type === 'text') {
      const match = EXPLICIT_ANCHOR.exec(last.content)
      if (match) {
        explicit = match[1]
        last.content = last.content.slice(0, match.index)
        inline.content = inline.content.replace(EXPLICIT_ANCHOR, '')
      }
    }
    const text = children.map((child) => child.content).join('').trim()
    const base = explicit ?? headingAnchor(text)
    const seen = used.get(base) ?? 0
    used.set(base, seen + 1)
    const anchor = seen === 0 ? base : `${base}-${seen + 1}`
    if (explicit && seen > 0) throw new Error(`docs/usage/${id}.md: duplicate anchor {#${explicit}}`)
    token.attrSet('id', anchor)
    const level = Number(token.tag.slice(1))
    if (level === 1) title = text
    else headings.push({ id: anchor, level, text })
  })
  return { id, title, html: md.renderer.render(tokens, md.options, {}), headings }
}

export function manualPlugin(directory: string): Plugin {
  return {
    name: 'labweaver-manual',
    resolveId(id) {
      return id === VIRTUAL_ID ? RESOLVED_ID : undefined
    },
    load(id) {
      if (id !== RESOLVED_ID) return undefined
      const chapters = MANUAL_CHAPTERS.map((chapter) => {
        const file = join(directory, `${chapter}.md`)
        this.addWatchFile(file)
        return renderChapter(chapter, readFileSync(file, 'utf8').replace(GENERATED_MARKERS, ''))
      })
      return `export const chapters = ${JSON.stringify(chapters)}\n`
    },
  }
}
