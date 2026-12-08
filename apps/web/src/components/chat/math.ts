import remarkMath from 'remark-math'
import rehypeKatex from 'rehype-katex'
import 'katex/dist/katex.min.css'

// Loaded only for replies containing math; fonts are served by Inyon itself.
export const remark = remarkMath
export { remarkDisplayMath as display } from './remarkDisplayMath.ts'
export const rehype = rehypeKatex
// A fresh macro table per reply prevents \gdef in one message from changing later replies.
export function options() {
  return {
    trust: false,
    strict: 'ignore' as const,
    maxExpand: 1000,
    maxSize: 20,
    macros: { '\\E': '\\mathbb{E}', '\\Reg': '\\operatorname{Reg}' },
  }
}
