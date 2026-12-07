type Node = { type: string; value?: string; children?: Node[] }

/** Accept only bare HTML line breaks; other HTML and code remain literal. */
export function remarkBreakTags() {
  return (tree: Node) => {
    function visit(node: Node) {
      if (!node.children) return
      node.children = node.children.map(child => {
        if (child.type === 'html' && /^<br\s*\/?>$/i.test(child.value ?? '')) return { type: 'break' }
        visit(child)
        return child
      })
    }
    visit(tree)
  }
}
