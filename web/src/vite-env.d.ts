/// <reference types="vite/client" />
declare module 'virtual:labweaver-manual' {
  export interface ManualHeading {
    id: string
    level: number
    text: string
  }
  export interface ManualChapter {
    id: 'student' | 'teacher' | 'research' | 'admin'
    title: string
    html: string
    headings: ManualHeading[]
  }
  export const chapters: ManualChapter[]
}
