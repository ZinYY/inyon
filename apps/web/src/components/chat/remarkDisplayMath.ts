type Node = {
  type: string
  position?: { start: { offset?: number } }
  data?: { hProperties?: Record<string, unknown> }
  children?: Node[]
}

/** remark-math treats same-line $$...$$ as inline; retain its display intent for KaTeX. */
export function remarkDisplayMath() {
  return (tree: Node, file: { value?: unknown }) => {
    const source = String(file.value ?? '')
    function visit(node: Node) {
      const offset = node.position?.start.offset
      if (node.type === 'inlineMath' && offset !== undefined && /^\$\$(?!\$)/.test(source.slice(offset, offset + 3))) {
        node.data ??= {}
        node.data.hProperties = { ...node.data.hProperties, className: ['language-math', 'math-display'] }
      }
      node.children?.forEach(visit)
    }
    visit(tree)
  }
}
