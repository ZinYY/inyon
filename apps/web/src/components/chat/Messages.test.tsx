import { afterEach, expect, test } from 'bun:test'
import { act, fireEvent, render, screen } from '@testing-library/react'
import { MemoryRouter } from 'react-router-dom'
import { AssistantTurn, PendingBubble, QueuedBubble, UserMessage, messagePreview, uploadName, WorkingIndicator } from './Messages.tsx'
import { ChatHost } from './agent.ts'
import { usePages, type Page } from '../../lib/pages.ts'
import { buildRows } from '../../lib/chat.ts'
import { item } from '../../test/fixtures.ts'
import { useStore } from '../../lib/store.ts'
import { ChatAgent } from './agent.ts'

test("an upload's chip shows the name it was picked with", () => {
  expect(uploadName('/home/me/.inyon/uploads/2026-10-13/d09c14d4-62c/184807-76855d-inyon-test.txt')).toBe('inyon-test.txt')
  // uploads from before the id was added
  expect(uploadName('/home/me/.inyon/uploads/2026-01-02/x/101010-photo.jpg')).toBe('photo.jpg')
  // a name that only looks like the prefix keeps the rest
  expect(uploadName('/home/me/.inyon/uploads/2026-10-13/x/184807-76855d-123456-notes.md')).toBe('123456-notes.md')
})

test('a message keeps its box when it goes from sent, or queued, to confirmed', () => {
  const padding = (el: Element) => el.className.split(' ').filter((c) => /^p[xy]-/.test(c)).sort()
  const [row] = buildRows([item.user('run the tests')])
  if (row.type !== 'user') throw new Error('not a user row')
  const confirmed = render(<UserMessage row={row} />)
  const expected = padding(screen.getByText('run the tests').closest('.bg-bubble')!)
  confirmed.unmount()
  render(<PendingBubble p={{ id: 'p1', text: 'run the tests', status: 'sent', at: 0 }} onRetry={() => {}} onDismiss={() => {}} />)
  expect(padding(screen.getByText('run the tests').closest('.bg-bubble')!)).toEqual(expected)
  render(<QueuedBubble text="then lint" agent="claude" />)
  expect(padding(screen.getByText('then lint').closest('.border-dashed')!)).toEqual(expected)
})

test('the working line fades in', () => {
  const { container } = render(<WorkingIndicator activity="Pondering…" />)
  expect(container.firstElementChild!.className).toContain('animate-fade-in')
})

// Ghostex #252: chat lost the leading indent of a message's lines
test('a message keeps the indent of its lines', () => {
  const text = 'fix this:\n    if x:\n        y()'
  const [row] = buildRows([item.user(text)])
  if (row.type !== 'user') throw new Error('not a user row')
  const { container } = render(<UserMessage row={row} />)
  const bubble = container.querySelector('.bg-bubble')!
  expect(bubble.className).toContain('whitespace-pre-wrap')
  expect(bubble.textContent).toContain('\n    if x:\n        y()')
})

afterEach(() => usePages.setState({ pages: null }))

test('a reply that links to a page shows it as a card that opens it, once the reply is done', () => {
  const page: Page = { host: 'hub:h1/local', slug: 'my-plan', id: 'hub:h1/local/my-plan', name: 'My plan', project: '/home/me/code', by: 'claude', added: 1, folder: '/home/me/code/plans' }
  usePages.setState({ pages: [page] })
  const text = 'Added it. Open it in the app at /pages/local/my-plan, and /pages/local/gone is gone.'
  const [done] = buildRows([item.text(text), item.user('thanks')])
  const [open] = buildRows([item.text(text)])
  if (done.type !== 'assistant' || open.type !== 'assistant') throw new Error('not a reply')
  const at = (row: typeof done) => render(<MemoryRouter><ChatHost.Provider value="hub:h1/laptop"><AssistantTurn row={row} live={false} /></ChatHost.Provider></MemoryRouter>)
  const shown = at(done)
  const card = screen.getByRole('link', { name: /My plan/ })
  expect(card.getAttribute('href')).toBe('/pages/hub%3Ah1%2Flocal/my-plan')
  expect(screen.getAllByRole('link').filter((l) => l.getAttribute('href')?.startsWith('/pages/'))).toHaveLength(1)
  shown.unmount()
  if (open.open) {
    at(open)
    expect(screen.queryByRole('link', { name: /My plan/ })).toBeNull()
  }
})

for (const kind of ['sent', 'pending', 'queued']) {
  test(`a folded ${kind} long message keeps the hidden text out of the DOM and expands losslessly`, () => {
    const text = "中文 customer's ".repeat(4000) + '\nTHE_EXACT_END'
    const [row] = buildRows([item.user(text)])
    if (row.type !== 'user') throw new Error('not a user row')
    const { container } = render(kind === 'sent' ? <UserMessage row={row} /> : kind === 'pending'
      ? <PendingBubble p={{ id: 'long', text, status: 'sending', at: 0 }} onRetry={() => {}} onDismiss={() => {}} />
      : <QueuedBubble text={text} agent="codex" />)
    expect(container.textContent!.length).toBeLessThan(1400)
    expect(container.textContent).not.toContain('THE_EXACT_END')
    fireEvent.click(screen.getByRole('button', { name: 'Show more' }))
    expect(container.textContent).toContain(text)
    fireEvent.click(screen.getByRole('button', { name: 'Show less' }))
    expect(container.textContent!.length).toBeLessThan(1400)
  })
}

test('folded previews bound line count and do not split a Unicode character', () => {
  expect(messagePreview('line\n'.repeat(50)).split('\n')).toHaveLength(18)
  expect(messagePreview('x'.repeat(1199) + '😀tail')).toBe('x'.repeat(1199))
})


test('a queued user message shows its full local date and time', () => {
  const [row] = buildRows([item.user('San Diego weather?', { queued: true, ts: new Date(2026, 11, 29, 23, 21).toISOString() })])
  if (row.type !== 'user') throw new Error('not a user row')
  render(<UserMessage row={row} />)
  expect(screen.getByText('2026/12/29 23:21')).toBeTruthy()
  expect(screen.getByText(/Sent while/)).toBeTruthy()
})

test('a completed agy turn uses the shared hover time and worked footer', () => {
  const reply = { ...item.text('Enjoy the San Diego waterfront.'), ts: new Date(2026, 11, 29, 23, 22).toISOString() }
  const [open] = buildRows([reply])
  const [done] = buildRows([reply, item.end(1108000)])
  if (open.type !== 'assistant' || done.type !== 'assistant') throw new Error('not a reply')
  const view = render(<AssistantTurn row={open} live={true} />)
  expect(screen.queryByText(/worked/)).toBeNull()
  view.rerender(<AssistantTurn row={done} live={false} />)
  const footer = screen.getByText('· worked 18m 28s').parentElement!
  expect(footer.className).toContain('group-hover:opacity-100')
  expect(footer.className).toContain('group-focus-within:opacity-100')
  expect(footer.textContent).toContain('2026/12/29 23:22· worked 18m 28s')
})


for (const agent of ['codex', 'antigravity', 'claude'] as const) {
  test(`${agent}: compact groups interleaved thinking and tools between visible replies`, () => {
    expect(useStore.getState().settings.toolDetail).toBe('compact')
    const records = [item.text('I will check the waterfront route.'), item.thinking('Compare nearby paths.'),
      item.tool('walk1', 'Bash', { command: 'date -u' }), item.result('walk1', '12:34 UTC'),
      item.thinking('Allow time for the bay breeze.'), item.tool('walk2', 'Read', { file_path: '/tmp/waterfront.txt' }),
      item.result('walk2', 'A sheltered path.'), item.text('Try the Embarcadero.'), item.end(12000)]
    const [row] = buildRows(records)
    if (row.type !== 'assistant') throw new Error('not a reply')
    const { container } = render(<ChatAgent.Provider value={agent}><AssistantTurn row={row} live={false} anchorParts /></ChatAgent.Provider>)
    expect(screen.getByText('I will check the waterfront route.')).toBeTruthy()
    expect(screen.getByText('Try the Embarcadero.')).toBeTruthy()
    expect(container.querySelectorAll('[data-work-group]')).toHaveLength(1)
    expect(container.querySelector('[data-work-details]')).toBeNull()
    expect(screen.queryByText('Compare nearby paths.')).toBeNull()
    const summary = screen.getByRole('button', { name: 'Thinking · Ran 2 tools' })
    fireEvent.click(summary)
    expect(summary.getAttribute('aria-expanded')).toBe('true')
    expect(screen.getByText('Compare nearby paths.')).toBeTruthy()
    expect(screen.getByText('Allow time for the bay breeze.')).toBeTruthy()
    expect(container.querySelectorAll('[data-work-details] .rounded-xl.border')).toHaveLength(2)
    fireEvent.click(summary)
    expect(container.querySelector('[data-work-details]')).toBeNull()
    expect(container.querySelectorAll('[data-chat-anchor]')).toHaveLength(3)
  })
}

test('a single tool folds; expanding keeps every step as live work arrives', () => {
  const first = [item.tool('route1', 'Bash', { command: 'date -u' })]
  const turn = (items: Parameters<typeof buildRows>[0]) => {
    const [row] = buildRows(items)
    if (row.type !== 'assistant') throw new Error('not a reply')
    return <AssistantTurn row={row} live />
  }
  const view = render(turn(first))
  const summary = screen.getByRole('button', { name: 'Running 1 tool…' })
  fireEvent.click(summary)
  const more = [...first, item.result('route1'), item.thinking('Choose a short walk.'),
    ...Array.from({ length: 8 }, (_, n) => item.tool(`route${n + 2}`, 'Read', { file_path: `/tmp/walk-${n}.txt` }))]
  view.rerender(turn(more))
  expect(view.container.querySelectorAll('[data-work-group]')).toHaveLength(1)
  expect(screen.getByRole('button', { name: 'Thinking · Running 9 tools…' }).getAttribute('aria-expanded')).toBe('true')
  expect(view.container.querySelectorAll('[data-work-details] .rounded-xl.border')).toHaveLength(9)
  view.rerender(turn([...more, item.text('The route is ready.'), item.end(20000)]))
  expect(screen.getByRole('button', { name: 'Thinking · Ran 9 tools' }).getAttribute('aria-expanded')).toBe('true')
  expect(screen.getByText('The route is ready.')).toBeTruthy()
})

test('compact keeps questions visible and Everything restores separate work rows', () => {
  const [row] = buildRows([item.thinking('Compare the paths.'), item.tool('q1', 'AskUserQuestion', {
    questions: [{ question: 'Do you prefer the bay or the beach?', options: [{ label: 'Bay' }, { label: 'Beach' }] }],
  }), item.tool('t1'), item.text('I can help with either.')])
  if (row.type !== 'assistant') throw new Error('not a reply')
  const view = render(<AssistantTurn row={row} live />)
  expect(screen.getByText('Do you prefer the bay or the beach?')).toBeTruthy()
  expect(view.container.querySelectorAll('[data-work-group]')).toHaveLength(2)
  act(() => useStore.getState().setSettings({ toolDetail: 'all' }))
  expect(view.container.querySelectorAll('[data-work-group]')).toHaveLength(0)
  expect(screen.getByText('Thinking')).toBeTruthy()
  expect(view.container.querySelectorAll('.rounded-xl.border')).toHaveLength(1)
})


test('a long collapsed work group mounts no thinking or tool bodies', () => {
  const [row] = buildRows([item.thinking('A long route analysis. '.repeat(10000)),
    ...Array.from({ length: 100 }, (_, n) => item.tool(`long-${n}`, 'Read', { file_path: `/tmp/route-${n}.txt` })),
    item.text('Enjoy the waterfront.'), item.end(20000)])
  if (row.type !== 'assistant') throw new Error('not a reply')
  const { container } = render(<AssistantTurn row={row} live={false} />)
  expect(container.querySelectorAll('[data-work-group]')).toHaveLength(1)
  expect(container.querySelectorAll('.rounded-xl.border')).toHaveLength(0)
  expect(container.textContent!.length).toBeLessThan(250)
  expect(screen.getByRole('button', { name: 'Thinking · Ran 100 tools' })).toBeTruthy()
})
