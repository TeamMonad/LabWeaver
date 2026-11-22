/// <reference types="vite/client" />

/** The user manual, rendered at build time by `vite-plugin-manual.ts`. */
declare module 'virtual:labweaver-manual' {
  export interface ManualHeading {
    id: string
    level: number
    text: string
  }
  export interface ManualChapter {
    id: 'student' | 'teacher' | 'research' | 'admin'
    title: string
    /** Trusted HTML rendered from repository Markdown. */
    html: string
    headings: ManualHeading[]
  }
  export const chapters: ManualChapter[]
}
