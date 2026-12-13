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
  let result = '', pending = '', fence = '', length = 0, listIndent = 0, pendingDollars = 0
  for (const line of text.match(/[^\n]*\n|[^\n]+$/g) ?? []) {
    const indent = line.match(/^[ \t]*/)?.[0].length ?? 0
    const list = line.match(/^[ \t]*(?:[-+*]|\d+[.)])[ \t]+/)
    if (!fence && list) listIndent = list[0].length
    else if (!fence && line.trim() && indent < listIndent) listIndent = 0
    // List continuation indentation is structural, not an indented code block.
    const logical = listIndent && indent >= listIndent ? line.slice(listIndent) : line
    const mark = logical.match(/^\s{0,3}(`{3,}|~{3,})/)
    const openMath = pendingDollars % 2 === 1
    if (fence) {
      result += line
      if (mark?.[1]?.[0] === fence && mark[1].length >= length && logical.slice(mark[0].length).trim() === '') fence = ''
    } else if (mark || (!openMath && /^(?: {4}|\t)/.test(logical))) {
      result += prose(pending) + line; pending = ''; pendingDollars = 0
      if (mark) { fence = mark[1]![0]!; length = mark[1]!.length }
    } else {
      pending += line
      pendingDollars += line.match(/(?<![\\$])\$\$(?!\$)/g)?.length ?? 0
    }
  }
  return result + prose(pending)
}
