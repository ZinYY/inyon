/** Normalize the TeX delimiters emitted by agents without touching code. */
export function mathDelimiters(text: string): string {
  const prose = (value: string) => value.replace(/(`+)[\s\S]*?\1|\\\\|\\\$|\\\(([\s\S]*?)\\\)|\\\[([\s\S]*?)\\\]|(?<!\$)\$\$(?!\$)([\s\S]*?)(?<![\\$])\$\$(?!\$)/g,
    (all, code, inline, block, dollars, offset: number) => {
      if (code || all === '\\\\' || all === '\\$') return all
      if (inline !== undefined) return `$${inline}$`
      if (block !== undefined) return `\n$$\n${block.trim()}\n$$\n`
      if (dollars === undefined || !dollars.includes('\n')) return all
      // A multiline $$ block must close on its own line. Otherwise remark-math
      // consumes the rest of the reply as TeX, including subsequent prose/tables.
      const prefix = value.slice(0, offset).match(/(?:^|\n)([ \t]*(?:>[ \t]*)*)[^\n]*$/)?.[1] ?? ''
      const open = dollars.startsWith('\n') ? '' : `\n${prefix}`
      const close = /\n[ \t>]*$/.test(dollars) ? '' : `\n${prefix}`
      return open || close ? `$$${open}${dollars}${close}$$\n${prefix}` : all
    })
  let result = '', pending = '', fence = '', length = 0
  for (const line of text.match(/[^\n]*\n|[^\n]+$/g) ?? []) {
    const mark = line.match(/^\s{0,3}(`{3,}|~{3,})/)
    if (fence) {
      result += line
      if (mark?.[1]?.[0] === fence && mark[1].length >= length && line.slice(mark[0].length).trim() === '') fence = ''
    } else if (mark || /^(?: {4}|\t)/.test(line)) {
      result += prose(pending) + line; pending = ''
      if (mark) { fence = mark[1]![0]!; length = mark[1]!.length }
    } else pending += line
  }
  return result + prose(pending)
}
