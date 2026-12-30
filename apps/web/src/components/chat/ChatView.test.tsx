import { ConfirmHost } from '../Confirm.tsx'
import { ContextMenuHost } from '../ui/ContextMenu.tsx'
import { afterAll, beforeEach, describe, expect, jest, mock, spyOn, test } from 'bun:test'
import { act, fireEvent, render, screen } from '@testing-library/react'
import type { ChatItem, SendState } from '@inyon/protocol'
import { ChatView, reconnect } from './ChatView.tsx'
import { GoalRow } from './Messages.tsx'
import { ForkButton, forkChecks } from './ForkButton.tsx'
import { buildRows } from '../../lib/chat.ts'
import { patchChat, useStore } from '../../lib/store.ts'
import { api } from '../../lib/api.ts'
import { socket } from '../../lib/socket.ts'
import { emit } from '../../test/fakes.ts'
import { agentPane, chatInfo, host, item } from '../../test/fixtures.ts'
import { flush } from '../../test/render.tsx'
import { forgetReadingPositions } from '../../lib/readingPosition.ts'
beforeEach(forgetReadingPositions)
const mockRecovery = () => spyOn(api, 'refreshConversation').mockImplementation(async () => {
  const chat = useStore.getState().chats['box:%1']
  return { reset: { t: 'chat.reset' as const, key: 'box:%1', info: chat.info!, items: chat.items, hasMore: chat.hasMore }, screen: chat.screen ?? { working: false, width: 80 } }
})

// bun keeps a spy in place for every test file after this one
afterAll(() => mock.restore())

const goalRow = (i: ChatItem) => {
  const [row] = buildRows([i])
  if (row.type !== 'goal') throw new Error('not a goal row')
  return <GoalRow row={row} />
}

describe('GoalRow', () => {
  test('native lifecycle states stay distinct from completion and clearing', () => {
    const { rerender } = render(goalRow(item.goal('test', { status: 'active' })))
    for (const [status, label] of [['paused', 'Paused'], ['active', 'Active'], ['blocked', 'Blocked'], ['budget_limited', 'Budget limit reached'], ['usage_limited', 'Usage limit reached'], ['future_state', 'Future state']]) {
      rerender(goalRow(item.goal('test', { status })))
      expect(screen.getByText(`Goal: ${label}`)).toBeTruthy()
      expect(screen.queryByText('Goal cleared')).toBeNull()
      expect(screen.queryByText('Goal met')).toBeNull()
    }
    rerender(goalRow(item.goal('test', { status: 'complete', met: true })))
    expect(screen.getByText('Goal met')).toBeTruthy()
  })

  test('set, met and cleared', () => {
    const { rerender } = render(goalRow(item.goal('all tests pass')))
    expect(screen.getByText('Goal set')).toBeTruthy()
    expect(screen.getByText('all tests pass')).toBeTruthy()
    rerender(goalRow(item.goal('all tests pass', { met: true, reason: '42 passed' })))
    expect(screen.getByText('Goal met')).toBeTruthy()
    expect(screen.getByText('42 passed')).toBeTruthy()
    rerender(goalRow(item.goal('all tests pass', { cleared: true })))
    expect(screen.getByText('Goal cleared')).toBeTruthy()
  })

  test('met wins over cleared, and a reason only shows once met', () => {
    const { rerender } = render(goalRow(item.goal('x', { met: true, cleared: true })))
    expect(screen.getByText('Goal met')).toBeTruthy()
    rerender(goalRow(item.goal('x', { reason: 'not yet' })))
    expect(screen.queryByText('not yet')).toBeNull()
  })
})

/** A conversation with every kind of row, many times over. */
function longConversation(turns: number): ChatItem[] {
  const items: ChatItem[] = []
  for (let t = 0; t < turns; t++) {
    items.push(
      item.user(`Question ${t}: look at /home/me/code/app.ts please`),
      item.thinking('Let me look.'),
      item.tool(`b${t}`, 'Bash', { command: 'ls -la', description: 'List files' }),
      item.result(`b${t}`, 'total 0'),
      item.tool(`e${t}`, 'Edit', { file_path: '/home/me/code/app.ts', old_string: 'a', new_string: 'b' }),
      { ...item.result(`e${t}`, 'ok'), meta: { filePath: '/home/me/code/app.ts', patch: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: ['-a', '+b'] }] } } as ChatItem,
      item.tool(`r${t}`, 'Read', { file_path: '/home/me/code/app.ts' }),
      item.text(`Answer ${t}:\n\n\`\`\`ts\nconst x = ${t}\n\`\`\`\n\n| a | b |\n|---|---|\n| 1 | 2 |`),
      item.end(1500),
    )
    if (t % 10 === 0) items.push(item.command('compact', '', 'Compacted'), item.notice('compact', 'Conversation compacted'))
    if (t % 15 === 0) items.push(item.goal('tests pass'), item.text('working on the goal'), item.notice('task', 'Background job finished'), item.notice('interrupted', 'Interrupted'))
    if (t % 20 === 0) {
      items.push(
        item.tool(`todo${t}`, 'TodoWrite', { todos: [{ content: 'Write tests', status: 'completed', activeForm: 'Writing tests' }] }),
        item.tool(`ask${t}`, 'AskUserQuestion', { questions: [{ question: 'Which?', options: [{ label: 'A' }, { label: 'B' }] }] }),
        item.tool(`plan${t}`, 'ExitPlanMode', { plan: '1. Do it' }),
        item.goal('tests pass', { met: true, reason: 'green' }),
        item.user('ls', { shell: true }),
      )
    }
  }
  return items
}

const rightClick = (element: Element) => {
  fireEvent.pointerDown(element, { pointerType: 'mouse', button: 2 })
  fireEvent.contextMenu(element, { button: 2 })
}

describe('ChatView', () => {
  const view = () => <ChatView host="box" pane="%1" agent="claude" onTerminal={() => {}} />
  const load = (items: ChatItem[], info = chatInfo({ sessionId: 'current' })) => act(() => emit({ t: 'chat.reset', key: 'box:%1', info, items, hasMore: true }))

  for (const agent of ['claude', 'codex', 'antigravity'] as const) {
    for (const kind of ['previous reply', 'final reply', 'reply with new input', 'user input'] as const) test(`fork a ${agent} ${kind} with the correct unsent draft`, async () => {
      const last = kind === 'final reply'
      const input = kind === 'user input'
      const arriving = kind === 'reply with new input'
      const target = '%6' + ({ claude: '1', codex: '2', antigravity: '3' }[agent]) + (input ? 2 : arriving ? 3 : Number(last))
      const machine = (pane: string, sessionId: string) => agentPane(pane, agent, { agent: { kind: agent, pid: 1, state: 'idle', sessionId } })
      useStore.setState({ connected: true, hosts: [host('box', { panes: [machine('%1', 'current'), machine(target, 'child')] })] })
      const go = mock((_pane: string) => {})
      const draft = '  Where in San Diego?\n'.repeat(80) + 'Sunset only.  '
      const source = [
        item.user('San Diego?'), item.text('Looking up a garden'), item.user('A garden?'), item.thinking('Parks'),
        item.text('Balboa Park'), item.end(), item.user(draft), item.text('Sunset Cliffs'), ...(agent === 'claude' ? [] : [item.end()]),
      ]
      const [, mid, , , first, , , final] = source
      const originalObserver = globalThis.IntersectionObserver
      globalThis.IntersectionObserver = class {
        constructor(private cb: IntersectionObserverCallback) {}
        observe(target: Element) { this.cb([{ target, isIntersecting: true } as IntersectionObserverEntry], this as unknown as IntersectionObserver) }
        disconnect() {}
        unobserve() {}
      } as unknown as typeof IntersectionObserver
      const checks = spyOn(api, 'checkForks').mockResolvedValue({ available: [true, false, false, true, true, true], rewindable: [true, false, false, false, true, false] })
      const fork = spyOn(api, 'forkBefore').mockResolvedValue({ pane: target, sessionId: 'child' })
      const refresh = spyOn(api, 'refreshConversation').mockResolvedValue({
        reset: { t: 'chat.reset', key: 'box:' + target, info: chatInfo({ agent, paneId: target, sessionId: 'child' }), items: source.slice(0, last || arriving ? 9 : 6), hasMore: false },
        screen: { working: false, width: 80 },
      })
      const renderPane = (pane: string) => <><ChatView key={pane} host="box" pane={pane} agent={agent} onTerminal={() => {}} onFork={go} /><ConfirmHost /></>
      const view = render(renderPane('%1'))
      try {
        load(source, chatInfo({ sessionId: 'current', agent }))
        await flush()
        const unavailable = await screen.findByRole('button', { name: 'Cannot fork this reply' }) as HTMLButtonElement
        expect(unavailable.disabled).toBe(true)
        fireEvent.click(unavailable)
        const disabledInput = screen.getByRole('button', { name: 'Cannot fork this message' }) as HTMLButtonElement
        expect(disabledInput.disabled).toBe(true)
        expect(disabledInput.querySelector('.rotate-45')).toBeTruthy()
        fireEvent.click(disabledInput)
        expect(fork).not.toHaveBeenCalled()
        expect(checks).toHaveBeenCalledTimes(1)
        expect(checks).toHaveBeenCalledWith('box', '%1', { agent, sessionId: 'current', message: source[0].uuid, ts: source[0].ts,
          afterReply: false, inputIndices: [0, 2, 4], also: [mid, source[2], first, source[6], final].map(i => [i.uuid, i.ts]) })
        const point = input ? source[6] : last || arriving ? final : first
        const button = input ? screen.getAllByRole('button', { name: 'Fork before this message' })[1]
          : screen.getAllByRole('button', { name: 'Fork after this reply' })[Number(last || arriving)]
        if (input) {
          expect(button.previousElementSibling?.getAttribute('aria-label')).toBe('Edit message')
          expect(button.previousElementSibling?.previousElementSibling?.tagName).toBe('SPAN')
          expect(button.nextElementSibling?.getAttribute('aria-label')).toBe('Rewind to here')
          expect(button.nextElementSibling?.nextElementSibling?.getAttribute('aria-label')).toBe('Copy')
        }
        if (input) fireEvent.click(button)
        else {
          const more = button.parentElement!.firstElementChild!
          expect(more.getAttribute('aria-label')).toBe('More reply actions')
          expect(more.nextElementSibling?.getAttribute('aria-label')).toBe('Copy')
          fireEvent.click(more)
          await flush()
          expect(screen.getAllByRole('menuitem').map(el => el.textContent)).toEqual(['Copy', 'Fork'])
          fireEvent.click(screen.getByRole('menuitem', { name: 'Fork' }))
          expect(checks).toHaveBeenCalledTimes(2)
          expect(checks).toHaveBeenLastCalledWith('box', '%1', { agent, sessionId: 'current', message: point.uuid, ts: point.ts,
            afterReply: true, inputIndices: [], also: [] })
        }
        expect(screen.getByText(input ? 'Fork before this message?' : 'Fork after this reply?')).toBeTruthy()
        expect(fork).not.toHaveBeenCalled()
        fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
        await flush()
        expect(fork).not.toHaveBeenCalled()
        expect(go).not.toHaveBeenCalled()
        expect(useStore.getState().chats['box:%1'].clearing).toBeUndefined()
        fireEvent.click(button)
        const latest = arriving ? [...source, item.user('date', { shell: true }), item.user(draft), item.user('Another San Diego stop?')] : source
        if (arriving) {
          load(latest, chatInfo({ sessionId: 'current', agent }))
          await flush()
        }
        fireEvent.click(screen.getByRole('button', { name: 'Fork' }))
        await flush()
        expect(fork).toHaveBeenCalledTimes(1)
        await flush()
        expect(fork).toHaveBeenCalledWith('box', '%1', { agent, sessionId: 'current', message: point.uuid, ts: point.ts, ...(!input && { afterReply: true }) })
        expect(go).toHaveBeenCalledWith(target)
        expect(useStore.getState().chats['box:%1'].items).toEqual(latest)
        view.rerender(renderPane(target))
        await flush()
        expect(view.container.querySelector('textarea')?.value).toBe(last ? '' : draft)
      } finally { globalThis.IntersectionObserver = originalObserver; checks.mockRestore(); fork.mockRestore(); refresh.mockRestore() }
    })

    for (const mode of ['edit', 'rewind']) test(`${agent} ${mode} cancels safely then targets the selected duplicate prompt`, async () => {
      const original = '  A San Diego beach?\n'.repeat(80) + '  Please keep it short.  '
      const edit = '  What about San Diego parks?\nOne name, please.  '
      const source = [item.user(original), item.text('La Jolla Shores'), item.end(), item.user(original), item.text('Coronado Beach'), item.end()]
      const selected = source[3]
      const machine = agentPane('%1', agent, { agent: { kind: agent, pid: 1, state: 'idle', sessionId: 'current' } })
      useStore.setState({ connected: true, hosts: [host('box', { panes: [machine] })] })
      const go = mock((_pane: string) => {})
      const check = spyOn(api, 'checkFork').mockResolvedValue({ canFork: true, canRewind: true })
      const fork = spyOn(api, 'forkBefore').mockResolvedValue({ pane: '%91', sessionId: 'child' })
      const rewind = spyOn(api, 'rewind').mockResolvedValue({ snapshot: {
        reset: { t: 'chat.reset', key: 'box:%1', info: chatInfo({ agent, sessionId: 'current' }), items: source.slice(0,3), hasMore: false },
        screen: { working: false, width: 80 }, draft: { text: '[Pasted text #1]', at: 42, source: 'terminal' },
      } })
      const send = spyOn(api, 'send').mockResolvedValue({})
      const target = mode === 'edit' ? '%91' : '%1'
      const refresh = spyOn(api, 'refreshConversation').mockResolvedValue({
        reset: { t: 'chat.reset', key: 'box:' + target, info: chatInfo({ agent, paneId: target, sessionId: mode === 'edit' ? 'child' : 'current' }), items: source.slice(0,3), hasMore: false },
        screen: { working: false, width: 80 }, draft: { text: '[Pasted text #1]', at: 42, source: 'terminal' },
      })
      const view = render(<><ChatView host="box" pane="%1" agent={agent} onTerminal={() => {}} onFork={go} /><ContextMenuHost /><ConfirmHost /></>)
      try {
        load(source, chatInfo({ sessionId: 'current', agent }))
        if (mode === 'edit') act(() => patchChat('box:%1', () => ({ screen: { working: true, width: 100 } })))
        await flush()
        for (const cancel of [true, false]) {
          rightClick(screen.getAllByText('Show more')[1].parentElement!)
          await flush()
          const actions = screen.getAllByRole('menuitem')
          expect(actions.slice(0, 3).map(b => b.textContent)).toEqual(['Copy','Edit','Fork'])
          expect((actions[3] as HTMLButtonElement).disabled).toBe(mode === 'edit')
          if (mode === 'edit') expect(screen.getByText('Wait for the session to be idle')).toBeTruthy()
          fireEvent.click(screen.getByRole('menuitem', { name: mode === 'edit' ? 'Edit' : 'Rewind' }))
          await flush()
          if (mode === 'edit') {
            const editor = screen.getByRole('textbox', { name: 'Edit message' }) as HTMLTextAreaElement
            expect(editor.value).toBe(original)
            fireEvent.change(editor, { target: { value: edit } })
          } else expect(screen.getByText('Rewind to here?')).toBeTruthy()
          expect(rewind).not.toHaveBeenCalled()
          expect(fork).not.toHaveBeenCalled()
          fireEvent.click(screen.getByRole('button', { name: cancel ? 'Cancel' : mode === 'edit' ? 'Submit' : 'Rewind' }))
          await flush()
        }
        const point = { agent, sessionId: 'current', message: selected.uuid, ts: selected.ts }
        if (mode === 'edit') {
          expect(fork).toHaveBeenCalledTimes(1)
          expect(fork).toHaveBeenCalledWith('box', '%1', { ...point, edit })
          expect(go).toHaveBeenCalledWith(target)
          expect(useStore.getState().chats['box:%1'].items).toEqual(source)
        } else {
          expect(refresh).not.toHaveBeenCalled()
          expect(rewind).toHaveBeenCalledTimes(1)
          expect(rewind).toHaveBeenCalledWith('box', '%1', { ...point, tail: [selected.uuid, selected.ts] })
          expect(useStore.getState().chats['box:%1'].items).toEqual(source.slice(0,3))
          expect(view.container.querySelector('textarea')?.value).toBe(original)
          fireEvent.change(view.container.querySelector('textarea')!, { target: { value: '' } })
        }
        expect(send).not.toHaveBeenCalled()
      } finally { check.mockRestore(); fork.mockRestore(); refresh.mockRestore(); rewind.mockRestore(); send.mockRestore() }
    })

    test(`fork a folded ${agent} input into an independent unsent draft`, async () => {
      const target = { claude: '%51', codex: '%52', antigravity: '%53' }[agent]
      const machine = (pane: string, sessionId: string) => agentPane(pane, agent, { agent: { kind: agent, pid: 1, state: 'idle', sessionId } })
      useStore.setState({ connected: true, hosts: [host('box', { panes: [machine('%1', 'current'), machine(target, 'child')] })] })
      const go = mock((_pane: string) => {})
      const text = 'Which San Diego beach?\n'.repeat(80) + 'Sunset only.'
      const prompt = item.user(text)
      const check = spyOn(api, 'checkFork').mockResolvedValue({ canFork: true })
      const fork = spyOn(api, 'forkBefore').mockResolvedValue({ pane: target, sessionId: 'child' })
      const refresh = spyOn(api, 'refreshConversation').mockResolvedValue({
        reset: { t: 'chat.reset', key: 'box:' + target, info: chatInfo({ agent, paneId: target, sessionId: 'child' }), items: [], hasMore: false },
        screen: { working: false, width: 80 },
      })
      const renderPane = (pane: string) => <><ChatView key={pane} host="box" pane={pane} agent={agent} onTerminal={() => {}} onFork={go} /><ContextMenuHost /><ConfirmHost /></>
      const view = render(renderPane('%1'))
      try {
        load([prompt], chatInfo({ sessionId: 'current', agent }))
        act(() => patchChat('box:%1', () => ({ screen: { working: true, width: 100 } })))
        await flush()
        rightClick(screen.getByText('Show more').parentElement!)
        expect(check).toHaveBeenCalledWith('box', '%1', { agent, sessionId: 'current', message: prompt.uuid, ts: prompt.ts })
        await flush()
        fireEvent.click(screen.getByRole('menuitem', { name: 'Fork' }))
        await flush()
        expect(fork).not.toHaveBeenCalled()
        fireEvent.click(screen.getByRole('button', { name: 'Fork' }))
        await flush()
        expect(fork).toHaveBeenCalledWith('box', '%1', { agent, sessionId: 'current', message: prompt.uuid, ts: prompt.ts })
        expect(refresh).toHaveBeenCalledWith('box', target, { agent, allowPrompt: true, session: 'child', freshFork: true })
        expect(go).toHaveBeenCalledWith(target)
        expect(useStore.getState().chats['box:%1'].items).toEqual([prompt])
        view.rerender(renderPane(target))
        await flush()
        expect(view.container.querySelector('textarea')?.value).toBe(text)
      } finally { check.mockRestore(); fork.mockRestore(); refresh.mockRestore() }
    })
  }

  test('a temporary batch failure retries only the check and respects the resulting denial', async () => {
    const checks = spyOn(api, 'checkForks').mockRejectedValueOnce(new Error('SSH timeout')).mockResolvedValue({ available: [true, false] })
    const fork = spyOn(api, 'forkBefore')
    const observer = globalThis.IntersectionObserver
    globalThis.IntersectionObserver = undefined as unknown as typeof IntersectionObserver
    try {
      useStore.setState({ connected: true, hosts: [host('box', { panes: [agentPane('%1', 'codex', { agent: { kind: 'codex', pid: 1, state: 'idle', sessionId: 'current' } })] })] })
      render(<ChatView host="box" pane="%1" agent="codex" onTerminal={() => {}} onFork={() => {}} />)
      load([item.user('San Diego?'), item.text('Balboa Park'), item.end()], chatInfo({ sessionId: 'current', agent: 'codex' }))
      expect(await screen.findByRole('button', { name: 'Fork before this message' }, { timeout: 2200 })).toBeTruthy()
      expect((screen.getByRole('button', { name: 'Cannot fork this reply' }) as HTMLButtonElement).disabled).toBe(true)
      checks.mockResolvedValueOnce({ available: [false] })
      fireEvent.click(screen.getByRole('button', { name: 'More reply actions' }))
      await flush()
      const denied = screen.getByRole('menuitem', { name: 'Cannot fork' })
      expect(denied.querySelector('.rotate-45')).toBeTruthy()
      fireEvent.click(denied)
      expect(checks).toHaveBeenCalledTimes(3)
      expect(fork).not.toHaveBeenCalled()
    } finally { globalThis.IntersectionObserver = observer; checks.mockRestore(); fork.mockRestore() }
  })

  test('each reply menu open checks again and ignores stale answers across rapid reopens', async () => {
    const checks = spyOn(api, 'checkForks').mockResolvedValue({ available: [true, true] })
    const fork = spyOn(api, 'forkBefore')
    const observer = globalThis.IntersectionObserver
    globalThis.IntersectionObserver = undefined as unknown as typeof IntersectionObserver
    try {
      useStore.setState({ connected: true, hosts: [host('box', { panes: [agentPane('%1', 'codex', { agent: { kind: 'codex', pid: 1, state: 'idle', sessionId: 'current' } })] })] })
      render(<ChatView host="box" pane="%1" agent="codex" onTerminal={() => {}} onFork={() => {}} />)
      load([item.user('San Diego sunset?'), item.text('Sunset Cliffs'), item.end()], chatInfo({ sessionId: 'current', agent: 'codex' }))
      const inline = await screen.findByRole('button', { name: 'Fork after this reply' }) as HTMLButtonElement
      const more = screen.getByRole('button', { name: 'More reply actions' })
      let resolve!: (result: { available: boolean[] }) => void
      checks.mockImplementationOnce(() => new Promise(done => { resolve = done }))
        .mockResolvedValueOnce({ available: [false] })
        .mockResolvedValueOnce({ available: [true] })
        .mockRejectedValueOnce(new Error('Offline'))
        .mockResolvedValueOnce({ available: [true] })
      const reopen = async () => {
        fireEvent.click(more)
        fireEvent.click(more)
        await flush()
      }
      fireEvent.click(more)
      expect(screen.getByRole('menuitem', { name: 'Copy' }).hasAttribute('disabled')).toBe(false)
      expect(screen.getByRole('menuitem', { name: 'Checking fork…' }).hasAttribute('disabled')).toBe(true)
      expect(inline.disabled).toBe(true)
      await reopen()
      expect(screen.getByRole('menuitem', { name: 'Cannot fork' })).toBeTruthy()
      resolve({ available: [true] })
      await flush()
      expect(screen.getByRole('menuitem', { name: 'Cannot fork' })).toBeTruthy()
      expect(inline.disabled).toBe(true)
      await reopen()
      expect(screen.getByRole('menuitem', { name: 'Fork' })).toBeTruthy()
      expect(inline.disabled).toBe(false)
      await reopen()
      expect(screen.getByRole('menuitem', { name: 'Cannot fork' })).toBeTruthy()
      expect(screen.getByRole('button', { name: 'Retry fork check' })).toBeTruthy()
      await reopen()
      expect(screen.getByRole('menuitem', { name: 'Fork' })).toBeTruthy()
      expect(checks).toHaveBeenCalledTimes(6)
      expect(fork).not.toHaveBeenCalled()
    } finally { globalThis.IntersectionObserver = observer; checks.mockRestore(); fork.mockRestore() }
  })

  test('a sustained outage offers a manual check, without ever creating a session', async () => {
    const checks = spyOn(api, 'checkForks').mockRejectedValue(new Error('SSH timeout'))
    const run = mock(() => {})
    const observer = globalThis.IntersectionObserver
    globalThis.IntersectionObserver = undefined as unknown as typeof IntersectionObserver
    jest.useFakeTimers()
    try {
      const actions = { observe: forkChecks('box', '%1', 'codex', 'current'), run }
      render(<ForkButton point={{ uuid: 'answer', ts: 'stamp' }} actions={actions} />)
      const advance = async (ms: number) => { act(() => jest.advanceTimersByTime(ms)); await flush() }
      await advance(100)
      await advance(750)
      await advance(2200)
      await advance(30000)
      expect(checks).toHaveBeenCalledTimes(3)
      checks.mockResolvedValue({ available: [true] })
      fireEvent.click(screen.getByRole('button', { name: 'Retry fork check' }))
      await advance(100)
      expect(checks).toHaveBeenCalledTimes(4)
      expect(screen.getByRole('button', { name: 'Fork after this reply' })).toBeTruthy()
      expect(run).not.toHaveBeenCalled()
    } finally { jest.useRealTimers(); globalThis.IntersectionObserver = observer; checks.mockRestore() }
  })

  test('a late fork check cannot enable another input or start a fork', async () => {
    const first = item.user('San Diego sunset')
    const steer = item.user('San Diego sunset')
    let resolve!: (result: { canFork: boolean }) => void
    const check = spyOn(api, 'checkFork')
      .mockImplementationOnce(() => new Promise((done) => { resolve = done }))
      .mockResolvedValueOnce({ canFork: false, reason: 'First input only' })
      .mockRejectedValueOnce(new Error('Offline'))
    const run = spyOn(api, 'forkBefore').mockRejectedValue(new Error('Unexpected fork'))
    try {
      useStore.setState({ connected: true, hosts: [host('box', { panes: [agentPane('%1', 'codex', { agent: { kind: 'codex', pid: 1, state: 'idle', sessionId: 'current' } })] })] })
      render(<><ChatView host="box" pane="%1" agent="codex" onTerminal={() => {}} onFork={() => {}} /><ContextMenuHost /></>)
      load([first, steer], chatInfo({ sessionId: 'current', agent: 'codex' }))
      const [one, two] = screen.getAllByText('San Diego sunset')
      expect(check).not.toHaveBeenCalled()
      rightClick(one)
      const disabled = (name: RegExp) => screen.getByRole('menuitem', { name }) as HTMLButtonElement
      for (const name of [/Checking fork/, /Checking edit/, /Checking rewind/]) expect(disabled(name).disabled).toBe(true)
      expect(disabled(/^Copy$/).disabled).toBe(false)
      fireEvent.keyDown(window, { key: 'Escape' })
      rightClick(two)
      await flush()
      expect(check.mock.calls.map((args) => args[2].message)).toEqual([first.uuid, steer.uuid])
      resolve({ canFork: true })
      await flush()
      expect(disabled(/Cannot fork/).disabled).toBe(true)
      for (const name of [/Cannot edit/, /Cannot rewind/]) {
        expect(disabled(name).disabled).toBe(true)
        expect(disabled(name).querySelector('.rotate-45')).toBeTruthy()
      }
      expect(screen.getByText('First input only')).toBeTruthy()
      fireEvent.click(disabled(/Cannot fork/))
      expect(run).not.toHaveBeenCalled()
      fireEvent.keyDown(window, { key: 'Escape' })
      rightClick(one)
      await flush()
      expect(disabled(/Cannot fork/).disabled).toBe(true)
      expect(screen.getByText(/Reopen to retry/)).toBeTruthy()
      fireEvent.keyDown(window, { key: 'Escape' })
      check.mockResolvedValueOnce({ canFork: true, canRewind: true })
        .mockResolvedValueOnce({ canFork: false, canRewind: false })
      const more = screen.getAllByRole('button', { name: 'More message actions' })[0]
      fireEvent.click(more)
      await flush()
      for (const label of [/^Edit$/, /^Fork$/, /^Rewind$/]) expect(disabled(label).disabled).toBe(false)
      fireEvent.click(more)
      await flush()
      for (const label of [/Cannot edit/, /Cannot fork/, /Cannot rewind/]) expect(disabled(label).disabled).toBe(true)
      expect(check).toHaveBeenCalledTimes(5)
      expect(run).not.toHaveBeenCalled()
      expect(useStore.getState().chats['box:%1'].clearing).toBeUndefined()
    } finally { check.mockRestore(); run.mockRestore() }
  })

  test('Copy uses the whole folded prompt and a stale fork never switches the source', async () => {
    const secure = Object.getOwnPropertyDescriptor(window, 'isSecureContext')
    const clipboard = Object.getOwnPropertyDescriptor(navigator, 'clipboard')
    const writeText = mock(async (_text: string) => {})
    const go = mock(() => {})
    const check = spyOn(api, 'checkFork').mockResolvedValue({ canFork: true })
    const fork = spyOn(api, 'forkBefore').mockRejectedValue(new Error('The conversation changed.'))
    const text = 'San Diego weather and beaches\n'.repeat(200) + 'End of the prompt.'
    const prompt = item.user(text)
    try {
      Object.defineProperty(window, 'isSecureContext', { value: true, configurable: true })
      Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
      useStore.setState({ connected: true, hosts: [host('box', { panes: [agentPane('%1', 'claude', { agent: { kind: 'claude', pid: 1, state: 'idle', sessionId: 'current' } })] })] })
      render(<><ChatView host="box" pane="%1" agent="claude" onTerminal={() => {}} onFork={go} /><ContextMenuHost /><ConfirmHost /></>)
      load([prompt])
      const click = async (name: string) => {
        rightClick(screen.getByText('Show more').parentElement!)
        if (name === 'Fork') await flush()
        fireEvent.click(screen.getByRole('menuitem', { name }))
        await flush()
      }
      await click('Copy')
      expect(writeText).toHaveBeenCalledWith(text)
      await click('Fork')
      fireEvent.click(screen.getByRole('button', { name: 'Fork' }))
      await flush()
      expect(fork).toHaveBeenCalledTimes(1)
      expect(go).not.toHaveBeenCalled()
      expect(useStore.getState().chats['box:%1'].clearing).toBeUndefined()
      expect(useStore.getState().chats['box:%1'].items).toEqual([prompt])
    } finally {
      check.mockRestore()
      fork.mockRestore()
      if (secure) Object.defineProperty(window, 'isSecureContext', secure)
      else Reflect.deleteProperty(window, 'isSecureContext')
      if (clipboard) Object.defineProperty(navigator, 'clipboard', clipboard)
      else Reflect.deleteProperty(navigator, 'clipboard')
    }
  })

  for (const width of [360, 1024]) test(`at ${width}px touch selection stays native and only right click opens actions`, async () => {
    const original = Object.getOwnPropertyDescriptor(window, 'innerWidth')
    const check = spyOn(api, 'checkFork').mockResolvedValue({ canFork: true })
    const fork = spyOn(api, 'forkBefore').mockRejectedValue(new Error('Unexpected fork'))
    try {
      Object.defineProperty(window, 'innerWidth', { value: width, configurable: true })
      useStore.setState({ connected: true, hosts: [host('box', { panes: [agentPane('%1', 'claude', { agent: { kind: 'claude', pid: 1, state: 'idle', sessionId: 'current' } })] })] })
      render(<><ChatView host="box" pane="%1" agent="claude" onTerminal={() => {}} onFork={() => {}} /><ContextMenuHost /><ConfirmHost /></>)
      load([item.user('San Diego gardens')])
      const bubble = screen.getByText('San Diego gardens')
      for (let i = 0; i < 2; i++) {
        fireEvent.pointerDown(bubble, { pointerType: 'touch', isPrimary: true })
        fireEvent.pointerUp(bubble, { pointerType: 'touch' })
      }
      fireEvent.doubleClick(bubble)
      const range = document.createRange()
      range.setStart(bubble.firstChild!, 0)
      range.setEnd(bubble.firstChild!, 3)
      window.getSelection()!.removeAllRanges()
      window.getSelection()!.addRange(range)
      expect(fireEvent.contextMenu(bubble)).toBe(true)
      expect(window.getSelection()!.toString()).toBe('San')
      expect(screen.queryByRole('toolbar', { name: 'Message actions' })).toBeNull()
      expect(screen.queryByRole('menu')).toBeNull()
      expect(check).not.toHaveBeenCalled()
      fireEvent.click(screen.getByRole('button', { name: 'More message actions' }))
      await flush()
      fireEvent.click(screen.getByRole('menuitem', { name: 'Edit' }))
      fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
      const restored = screen.getByText('San Diego gardens')
      expect(fireEvent.contextMenu(restored, { button: 2 })).toBe(true)
      fireEvent.pointerDown(restored, { pointerType: 'touch', button: 0 })
      fireEvent.pointerCancel(restored)
      expect(fireEvent.contextMenu(restored, { button: 2 })).toBe(true)
      expect(screen.queryByRole('menu')).toBeNull()
      rightClick(restored)
      await flush()
      expect(screen.getByRole('menuitem', { name: 'Copy' })).toBeTruthy()
      fireEvent.click(screen.getByRole('menuitem', { name: 'Fork' }))
      await flush()
      expect(screen.getByText('Fork before this message?')).toBeTruthy()
      fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
      await flush()
      expect(fork).not.toHaveBeenCalled()
    } finally {
      check.mockRestore()
      fork.mockRestore()
      window.getSelection()!.removeAllRanges()
      if (original) Object.defineProperty(window, 'innerWidth', original)
      else Reflect.deleteProperty(window, 'innerWidth')
    }
  })

  test('a missed session reset retains readable history with locked input until recovery', () => {
    jest.useFakeTimers()
    const refresh = spyOn(socket, 'refreshChat')
    refresh.mockClear()
    const h = host('box', { panes: [agentPane('%1', 'claude', { agent: { kind: 'claude', pid: 1, state: 'idle', sessionId: 'current' } })] })
    useStore.setState({ connected: true, hosts: [h] })
    const rendered = render(view())
    try {
      load([item.user('Previous session message')], chatInfo({ sessionId: 'previous' }))
      expect(screen.getByText('Previous session message')).toBeTruthy()
      act(() => jest.advanceTimersByTime(2999))
      expect(refresh).not.toHaveBeenCalled()
      act(() => jest.advanceTimersByTime(1))
      expect(refresh).toHaveBeenCalledWith('box', '%1')
      load([], chatInfo({ sessionId: 'current' }))
      expect(screen.queryByText('Loading the conversation')).toBeNull()
      act(() => jest.advanceTimersByTime(15000))
      expect(refresh).toHaveBeenCalledTimes(1)
    } finally {
      rendered.unmount()
      jest.useRealTimers()
    }
  })

  test('a message that failed because the connection dropped goes out again once it is back', async () => {
    const recovery = mockRecovery()
    useStore.setState({ connected: false, hosts: [host('box')] })
    const send = spyOn(api, 'send').mockResolvedValue({ ok: true } as any)
    render(view())
    load(longConversation(1))
    act(() => patchChat('box:%1', () => ({ pending: [
      { id: 'lost', text: 'run the tests', status: 'failed', at: Date.now(), error: 'Network error', retryable: true },
      { id: 'refused', text: 'nope', status: 'failed', at: Date.now(), error: 'pane is gone' },
    ] })))
    await flush()
    expect(send).not.toHaveBeenCalled()
    act(() => useStore.setState({ connected: true }))
    await flush()
    expect(send.mock.calls.map((c) => c[3])).toEqual(['lost'])
    expect(useStore.getState().chats['box:%1'].pending.find((p) => p.id === 'lost')?.status).toBe('sent')
    send.mockRestore()
    recovery.mockRestore()
  })

  test('a message whose resend fails again waits for a tap instead of going round on every reconnect', async () => {
    const recovery = mockRecovery()
    // a request the browser refuses outright looks like a dropped connection (a TypeError) too
    useStore.setState({ connected: false, hosts: [host('box')] })
    const send = spyOn(api, 'send').mockRejectedValue(new TypeError('Failed to fetch'))
    render(view())
    load(longConversation(1))
    act(() => patchChat('box:%1', () => ({ pending: [{ id: 'lost', text: 'run the tests', status: 'failed', at: Date.now(), error: 'Network error', retryable: true }] })))
    for (let i = 0; i < 3; i++) {
      act(() => useStore.setState({ connected: true }))
      await flush()
      act(() => useStore.setState({ connected: false }))
      await flush()
    }
    expect(send).toHaveBeenCalledTimes(1)
    const p = useStore.getState().chats['box:%1'].pending[0]!
    expect(p).toMatchObject({ status: 'failed', error: 'Failed to fetch', retryable: false })
    send.mockRestore()
    recovery.mockRestore()
  })

  test('compact merges recorded tools and streaming thinking into one group without duplicating the final reply', async () => {
    useStore.setState({ connected: true, hosts: [host('box', { panes: [agentPane('%1', 'codex', { agent: { kind: 'codex', pid: 1, state: 'idle', sessionId: 'current' } })] })] })
    const { container } = render(<ChatView host="box" pane="%1" agent="codex" onTerminal={() => {}} />)
    const tool = item.tool('bay', 'Bash', { command: 'date -u' })
    load([item.user('What time is it in San Diego?'), tool, item.result('bay')], chatInfo({ sessionId: 'current', agent: 'codex' }))
    act(() => emit({ t: 'chat.screen', key: 'box:%1', screen: { working: true, width: 120 } }))
    act(() => emit({ t: 'chat.live', key: 'box:%1', items: [{ id: 'thought-bay', kind: 'thinking', text: 'Check the local time.' }] }))
    await flush()
    expect(container.querySelectorAll('[data-work-group]')).toHaveLength(1)
    fireEvent.click(screen.getByRole('button', { name: 'Thinking… · Ran 1 tool' }))
    expect(screen.getByText('Check the local time.')).toBeTruthy()
    act(() => emit({ t: 'chat.live', key: 'box:%1', items: [{ id: 'thought-bay', kind: 'thinking', text: 'Check the local time.' }, { id: 'reply-bay', kind: 'text', text: 'Enjoy your afternoon walk.' }] }))
    await flush()
    expect(container.querySelectorAll('[data-work-group]')).toHaveLength(1)
    expect(screen.getAllByText('Enjoy your afternoon walk.')).toHaveLength(1)
    act(() => emit({ t: 'chat.append', key: 'box:%1', items: [{ ...item.thinking('Check the local time.'), uuid: 'thought-bay' }, { ...item.text('Enjoy your afternoon walk.'), uuid: 'reply-bay' }, item.end(10000)] }))
    act(() => emit({ t: 'chat.screen', key: 'box:%1', screen: { working: false, width: 120 } }))
    await flush()
    expect(container.querySelectorAll('[data-work-group]')).toHaveLength(1)
    expect(screen.getAllByText('Enjoy your afternoon walk.')).toHaveLength(1)
    expect(screen.getByRole('button', { name: 'Thinking · Ran 1 tool' }).getAttribute('aria-expanded')).toBe('true')
  })

  test("Codex's reply shows as it is written, and the finished message takes its place once", async () => {
    useStore.setState({ connected: true, hosts: [host('box', { panes: [agentPane('%1', 'codex', { agent: { kind: 'codex', pid: 1, state: 'idle', sessionId: 'current' } })] })] })
    const { container } = render(<ChatView host="box" pane="%1" agent="codex" onTerminal={() => {}} />)
    load([item.user('say hi again')], chatInfo({ sessionId: 'current', agent: 'codex', turn: { id: 't1', startedAt: Date.now() - 5000 } }))
    act(() => emit({ t: 'chat.screen', key: 'box:%1', screen: { working: true, activity: 'Working', width: 120 } }))
    act(() => emit({ t: 'chat.live', key: 'box:%1', items: [{ id: 'rs_1', kind: 'thinking', text: 'Keeping it short' }, { id: 'msg_1', kind: 'text', text: 'Hi ag' }] }))
    await flush()
    expect(container.querySelector('[data-live]')).toBeTruthy()
    expect(screen.getByText('Hi ag')).toBeTruthy()
    expect(screen.getByText('Thinking')).toBeTruthy()
    // the working line counts the turn's time from the agent's own record
    expect(screen.getByText('Working')).toBeTruthy()
    expect(screen.getByText(/^\s*5s$/)).toBeTruthy()
    act(() => emit({ t: 'chat.live', key: 'box:%1', items: [{ id: 'rs_1', kind: 'thinking', text: 'Keeping it short' }, { id: 'msg_1', kind: 'text', text: 'Hi again!' }] }))
    await flush()
    expect(screen.getAllByText('Hi again!')).toHaveLength(1)
    // the record arrives with the same id: one copy on screen, from the record, no live bubble left for it
    const recorded = { ...item.text('Hi again!'), uuid: 'msg_1', msgId: 'msg_1' }
    act(() => emit({ t: 'chat.append', key: 'box:%1', items: [recorded, { ...item.thinking('Keeping it short'), uuid: 'rs_1' }, item.end(1239)] }))
    act(() => emit({ t: 'chat.screen', key: 'box:%1', screen: { working: false, width: 120 } }))
    await flush()
    expect(screen.getAllByText('Hi again!')).toHaveLength(1)
    expect(container.querySelector('[data-live]')).toBeNull()
    expect(screen.queryByText('Working')).toBeNull()
  })

  test("a question Codex asked mid-turn is told apart from a prompt while it waits", async () => {
    useStore.setState({ connected: true, hosts: [host('box', { panes: [agentPane('%1', 'codex', { agent: { kind: 'codex', pid: 1, state: 'idle', sessionId: 'current' } })] })] })
    render(<ChatView host="box" pane="%1" agent="codex" onTerminal={() => {}} />)
    load([item.user('ask me'), item.tool('call_q', 'AskUserQuestion', { questions: [{ question: 'Colour', options: [{ label: 'Red' }, { label: 'Blue' }] }] })], chatInfo({ sessionId: 'current', agent: 'codex' }))
    act(() => emit({ t: 'chat.screen', key: 'box:%1', screen: { working: true, activity: 'Working', questions: 1, width: 120 } }))
    await flush()
    expect(screen.getByText('Codex is asking')).toBeTruthy()
    expect(screen.getByText('Red · Blue')).toBeTruthy()
    act(() => emit({ t: 'chat.append', key: 'box:%1', items: [{ ...item.result('call_q', 'Colour: Red'), meta: { answers: { Colour: 'Red' } } } as ChatItem] }))
    await flush()
    expect(screen.getByText('Question answered')).toBeTruthy()
    expect(screen.getByText('Red')).toBeTruthy()
  })


  test('an unanswered async text question remains answerable after Codex ends its turn', async () => {
    useStore.setState({ connected: true, hosts: [host('box', { panes: [agentPane('%1', 'codex', { agent: { kind: 'codex', pid: 1, state: 'idle', sessionId: 'current' } })] })] })
    render(<ChatView host="box" pane="%1" agent="codex" onTerminal={() => {}} />)
    load([item.user('ask me'), item.tool('call_text', 'AskUserQuestion', { async: true, questions: [{ question: 'What label?', options: [] }] }), item.end(100)], chatInfo({ sessionId: 'current', agent: 'codex' }))
    act(() => emit({ t: 'chat.screen', key: 'box:%1', screen: { working: false, width: 120 } }))
    await flush()
    const answer = "Teal's shade\n中文"
    fireEvent.change(screen.getByRole('textbox', { name: 'Your answer' }), { target: { value: answer } })
    fireEvent.click(screen.getByRole('button', { name: 'Send answer' }))
    expect(api.questionReply).toHaveBeenCalledWith('box', '%1', 'current', 'call_text', 0, answer)
    act(() => emit({ t: 'chat.append', key: 'box:%1', items: [{ ...item.result('call_text', 'answered'), meta: { answers: { 'What label?': answer } } } as ChatItem] }))
    await flush()
    expect(screen.queryByRole('textbox', { name: 'Your answer' })).toBeNull()
    expect(screen.getByText('Question answered')).toBeTruthy()
  })

  // the terminal draws only the highlighted option's preview, so the card shows every one
  test("a question's choices show what they mean and their previews", async () => {
    useStore.setState({ connected: true, hosts: [host('box', { panes: [agentPane('%1', 'claude', { agent: { kind: 'claude', pid: 1, state: 'idle', sessionId: 'current' } })] })] })
    render(view())
    const options = [
      { label: 'Heading', description: 'The session name heads the group.', preview: '┌──────┐\n│ Legato │\n└──────┘' },
      { label: 'On each row', description: 'Each page says where it came from.' },
    ]
    load([item.user('ask me'), item.tool('call_p', 'AskUserQuestion', { questions: [{ question: 'Where should it show?', options }] })])
    await flush()
    expect(screen.getByText('The session name heads the group.')).toBeTruthy()
    expect(screen.getByText('Each page says where it came from.')).toBeTruthy()
    expect(screen.getByText(/│ Legato │/).tagName).toBe('PRE')
    expect(screen.queryByText('Heading · On each row')).toBeNull()
  })

  test('a turn that stopped on an error says why under the last message, until the next prompt', async () => {
    const stopped = (failure?: { error: string }) => host('box', { panes: [agentPane('%1', 'claude', { agent: { kind: 'claude', pid: 1, state: 'idle', sessionId: 'current', failure } })] })
    useStore.setState({ connected: true, hosts: [stopped({ error: 'authentication_failed' })] })
    render(view())
    load([item.user('hi'), item.text('Hello')])
    await flush()
    expect(screen.getByRole('status').textContent).toBe('Stopped: signed out')
    act(() => useStore.setState({ hosts: [stopped()] }))
    expect(screen.queryByText('Stopped: signed out')).toBeNull()
  })

  test('renders a long conversation without throwing', async () => {
    useStore.setState({ connected: true, hosts: [host('box')] })
    render(view())
    load(longConversation(60))
    await flush()
    expect(screen.getByText(/^Question 0:/)).toBeTruthy()
    expect(screen.getByText(/^Answer 59:/)).toBeTruthy()
    expect(screen.getAllByText('Goal met').length).toBeGreaterThan(0)
    expect(screen.getByText('Earlier messages')).toBeTruthy()
    expect(screen.getByRole('textbox')).toBeTruthy()
  })

  test('previous prompt keeps the double-tap destination across a tool-only page', async () => {
    useStore.setState({ connected: true, hosts: [host('box')] })
    const sent = spyOn(socket, 'send').mockImplementation(() => {})
    const earlier = item.user('Where to walk in San Diego?')
    const tools = [item.tool('park', 'Read', { file_path: 'balboa-park.md' }), item.result('park', 'Balboa Park')]
    const { container } = render(view())
    load([item.user('Where to walk in San Diego?'), item.user('pwd', { shell: true }), item.text('By the harbor.')])
    await flush()
    const scroller = container.querySelector<HTMLElement>('.overflow-y-auto')!
    Object.defineProperties(scroller, {
      scrollHeight: { value: 2000 }, clientHeight: { value: 500 },
      scrollTop: { value: 1500, writable: true, configurable: true },
    })
    const prompts = () => [...container.querySelectorAll<HTMLElement>('[data-user-message]')]
    expect(prompts()).toHaveLength(1)
    const at = (row: HTMLElement, y: number) => {
      row.getBoundingClientRect = () => new DOMRect(0, y - scroller.scrollTop, 200, 48)
    }
    at(prompts()[0], 1000)
    const up = () => screen.getByLabelText('Previous user message')
    const frame = () => act(async () => { await new Promise(resolve => requestAnimationFrame(resolve)) })
    const motion = spyOn(window, 'matchMedia').mockReturnValue({ matches: true } as MediaQueryList)
    try {
      fireEvent.click(up())
      fireEvent.click(up())
      expect(up().hasAttribute('disabled')).toBe(true)
      act(() => emit({ t: 'chat.more', key: 'box:%1', items: tools, hasMore: true }))
      await frame()
      expect(sent.mock.calls.filter(([m]) => m.t === 'chat.more')).toHaveLength(2)
      act(() => emit({ t: 'chat.more', key: 'box:%1', items: [earlier], hasMore: false }))
      at(prompts()[0], 400)
      await frame()
      await frame()
      expect(scroller.scrollTop).toBe(388)
      expect(screen.queryByLabelText('Previous user message')).toBeNull()
    } finally {
      motion.mockRestore()
      sent.mockRestore()
    }
  })

  test('an old bookmark with only a device snapshot does not page a missing pane', async () => {
    useStore.setState({ connected: true, hosts: [host('box', { panes: [] })] })
    render(view())
    load([item.text('San Diego Bay')])
    act(() => patchChat('box:%1', () => ({ stale: true })))
    await flush()
    expect(screen.queryByText('Earlier messages')).toBeNull()
    expect(screen.queryByLabelText('Previous user message')).toBeNull()
    expect(screen.getByText('San Diego Bay')).toBeTruthy()
  })

  test('down advances through prompts then returns to the natural bottom after a short last reply', async () => {
    useStore.setState({ connected: true, hosts: [host('box')] })
    const { container } = render(view())
    load([item.user('San Diego?'), item.text('Harbor.'), item.user('Sunset?'), item.text('Yes.'), item.user('Tonight?'), item.text('Yes.')])
    await flush()
    const el = container.querySelector<HTMLElement>('.overflow-y-auto')!
    Object.defineProperties(el, {
      scrollHeight: { get: () => 2000 + (parseInt(el.style.paddingBottom) || 0) }, clientHeight: { value: 500 },
      scrollTop: { value: 388, writable: true, configurable: true },
    })
    el.firstElementChild!.getBoundingClientRect = () => new DOMRect(0, -el.scrollTop, 320, 2000)
    const rows = [...el.querySelectorAll<HTMLElement>('[data-user-message]')]
    rows.forEach((row, i) => {
      row.getBoundingClientRect = () => new DOMRect(0, 400 + i * 700 - el.scrollTop, 200, 48)
    })
    fireEvent.scroll(el)
    const motion = spyOn(window, 'matchMedia').mockReturnValue({ matches: true } as MediaQueryList)
    const bottom = spyOn(el, 'scrollTo')
    try {
      for (const top of [1088, 1788]) {
        fireEvent.click(screen.getByLabelText('Next user message'))
        await act(async () => { await new Promise(resolve => requestAnimationFrame(resolve)) })
        fireEvent.scroll(el)
        expect(el.scrollTop).toBe(top)
      }
      expect(el.style.paddingBottom).toBe('288px')
      fireEvent.click(screen.getByLabelText('Jump to latest'))
      expect(el.style.paddingBottom).toBe('')
      expect(bottom).toHaveBeenCalledWith({ top: 2000, behavior: 'auto' })
    } finally {
      bottom.mockRestore()
      motion.mockRestore()
    }
  })

  test('manual input cancels a pending previous prompt search and empty replies never loop', async () => {
    useStore.setState({ connected: true, hosts: [host('box')] })
    const sent = spyOn(socket, 'send').mockImplementation(() => {})
    const earlier = item.text('Balboa Park')
    const { container } = render(view())
    load([item.text('San Diego Bay')])
    await flush()
    const up = screen.getByLabelText('Previous user message')
    fireEvent.click(up)
    fireEvent.wheel(container.querySelector('.overflow-y-auto')!, { deltaY: 100 })
    act(() => emit({ t: 'chat.more', key: 'box:%1', items: [earlier], hasMore: true }))
    await act(async () => { await new Promise(resolve => requestAnimationFrame(resolve)) })
    expect(sent.mock.calls.filter(([m]) => m.t === 'chat.more')).toHaveLength(1)
    fireEvent.click(up)
    act(() => emit({ t: 'chat.more', key: 'box:%1', items: [], hasMore: true }))
    await act(async () => { await new Promise(resolve => requestAnimationFrame(resolve)) })
    expect(up.hasAttribute('disabled')).toBe(false)
    expect(sent.mock.calls.filter(([m]) => m.t === 'chat.more')).toHaveLength(2)
    sent.mockRestore()
  })

  test('scrolling up near the top loads earlier messages by itself', async () => {
    useStore.setState({ connected: true, hosts: [host('box')] })
    const sent = spyOn(socket, 'send').mockImplementation(() => {})
    const { container } = render(view())
    load(longConversation(10))
    await flush()
    const el = container.querySelector('.overflow-y-auto') as HTMLElement
    let top = 4000
    Object.defineProperty(el, 'scrollHeight', { configurable: true, value: 5000 })
    Object.defineProperty(el, 'clientHeight', { configurable: true, value: 800 })
    Object.defineProperty(el, 'scrollTop', { configurable: true, get: () => top, set: (v) => void (top = v) })
    const scrollTo = (y: number) => act(() => {
      top = y
      el.dispatchEvent(new Event('scroll'))
    })
    scrollTo(4200)
    // the reader wheels up: far from the top nothing is fetched, near it the earlier page is
    act(() => void el.dispatchEvent(new WheelEvent('wheel', { deltaY: -100 })))
    scrollTo(2500)
    expect(sent.mock.calls.some(([m]) => m.t === 'chat.more')).toBe(false)
    scrollTo(300)
    expect(sent.mock.calls.filter(([m]) => m.t === 'chat.more')).toHaveLength(1)
    // Earlier messages share the composer wait, leaving the reading area intact.
    expect(screen.getByText('Loading earlier messages')).toBeTruthy()
    expect(container.querySelectorAll('.skeleton')).toHaveLength(0)
    expect(container.querySelector('.animate-spin')).not.toBeNull()
    // only one request at a time, and an empty answer still ends the wait
    scrollTo(100)
    expect(sent.mock.calls.filter(([m]) => m.t === 'chat.more')).toHaveLength(1)
    act(() => emit({ t: 'chat.more', key: 'box:%1', items: [], hasMore: true }))
    await flush()
    expect(screen.queryByText('Loading earlier messages')).toBeNull()
    expect(screen.getByText('Earlier messages')).toBeTruthy()
    sent.mockRestore()
  })

  test('keeps rendering as items stream in and the ledger moves', async () => {
    useStore.setState({ connected: true, hosts: [host('box')] })
    render(view())
    load(longConversation(5))
    const at = Date.now()
    act(() => patchChat('box:%1', () => ({ pending: [{ id: 's1', text: 'next step', status: 'sent', at }] })))
    expect(screen.getByText('next step')).toBeTruthy()
    const sends: SendState[] = [{ id: 's1', text: 'next step', at, state: 'delivered' }]
    act(() => {
      emit({ t: 'chat.info', key: 'box:%1', info: chatInfo({ sends, queue: ['queued thing'] }) })
      emit({ t: 'chat.append', key: 'box:%1', items: [item.user('next step'), item.text('streaming…')] })
      emit({ t: 'chat.screen', key: 'box:%1', screen: { working: true, width: 80, activity: 'Pondering… (3s · esc to interrupt)' } })
    })
    await flush()
    expect(screen.getAllByText('next step')).toHaveLength(1)
    expect(screen.getByText('queued thing')).toBeTruthy()
    expect(screen.getByText('Pondering…')).toBeTruthy()
  })

  test("another device's send shows until it arrives", async () => {
    useStore.setState({ connected: true, hosts: [host('box')] })
    render(view())
    load([item.user('hi')], chatInfo({ sends: [{ id: 'other', text: 'from my laptop', at: Date.now(), state: 'sending' }] }))
    await flush()
    expect(screen.getByText('from my laptop')).toBeTruthy()
    expect(screen.getByText('Sending from another device')).toBeTruthy()
  })

  test('an empty conversation and an ended session', async () => {
    useStore.setState({ connected: true, hosts: [host('box')] })
    render(view())
    load([])
    expect(screen.getByText('New conversation')).toBeTruthy()
    load([], chatInfo({ running: false }))
    expect(screen.getByText('No agent is running in this pane')).toBeTruthy()
  })

  for (const kind of ['codex', 'claude'] as const) test(`${kind} retains cached history with locked input until the current session is identified`, async () => {
    const current = agentPane('%1', kind)
    useStore.setState({ connected: true, hosts: [host('box', { panes: [current] })] })
    render(<ChatView host="box" pane="%1" agent={kind} onTerminal={() => {}} />)
    load([item.user('Previous session message')], chatInfo({ sessionId: 'previous' }))
    expect(screen.getByText('Waiting to identify this conversation')).toBeTruthy()
    expect(screen.getByText('Previous session message')).toBeTruthy()
    expect((screen.getByLabelText(`Message ${kind === 'claude' ? 'Claude Code' : 'Codex'}`) as HTMLTextAreaElement).disabled).toBe(true)
    act(() => {
      useStore.setState({ hosts: [host('box', { panes: [{ ...current, agent: { ...current.agent!, sessionId: 'current' } }] })] })
      emit({ t: 'chat.reset', key: 'box:%1', info: chatInfo({ sessionId: 'current' }), items: [], hasMore: false })
    })
    expect(screen.queryByText('Waiting to identify this conversation')).toBeNull()
    expect(screen.getByText('New conversation')).toBeTruthy()
    expect(screen.queryByText('Previous session message')).toBeNull()
    load([item.user('Current session message')], chatInfo({ sessionId: 'current' }))
    expect(screen.getByText('Current session message')).toBeTruthy()
  })

  test('a message waiting to go still shows, with its buttons, when no agent is running', async () => {
    const sends = [{ id: 'd-1', host: 'box', pane: '%1', text: 'run the tests', at: Date.now() + 3600_000 }]
    act(() => emit({ t: 'overview', hosts: [host('box')], organize: { v: 2, sessions: [], projects: [], groups: [], spaces: [], sends } }))
    useStore.setState({ connected: true })
    render(view())
    load([], chatInfo({ running: false }))
    expect(screen.getByText('No agent is running in this pane')).toBeTruthy()
    expect(screen.getByText(/^Sends at /)).toBeTruthy()
    expect(screen.getByRole('button', { name: 'Cancel' })).toBeTruthy()
    act(() => emit({ t: 'overview', hosts: [] }))
  })

  test('initial loading and catch-up use a spinner in the composer only', async () => {
    useStore.setState({ connected: true, hosts: [host('box')] })
    const { container } = render(view())
    expect(screen.getByRole('status').textContent).toContain('Loading the conversation')
    expect(container.querySelectorAll('.skeleton')).toHaveLength(0)
    expect(container.querySelector('.animate-spin')).not.toBeNull()
    act(() => emit({ t: 'chat.progress', key: 'box:%1', done: 40, total: 100 }))
    expect(screen.getByRole('status').textContent).toContain('Loading the conversation · 40%')
    load([item.user('hello')])
    await flush()
    expect(screen.queryByText(/Loading the conversation/)).toBeNull()
    expect(screen.getByText('hello')).toBeTruthy()
  })

  test('catching up shows a quiet progress line, and the result lands in one go', async () => {
    useStore.setState({ connected: true, hosts: [host('box')] })
    render(view())
    load([item.user('before you left')])
    act(() => {
      emit({ t: 'chat.progress', key: 'box:%1', done: 40, total: 100 })
      emit({ t: 'chat.screen', key: 'box:%1', screen: { working: true, width: 80, activity: 'Pondering…' } })
    })
    expect(screen.getByRole('status').textContent).toContain('Loading the conversation')
    expect(screen.getByRole('status').textContent).toContain('40%')
    expect(screen.queryByText('Pondering…')).toBeNull()
    load([item.user('before you left'), item.text('done while you were away')])
    await flush()
    expect(screen.queryByText(/Catching up/)).toBeNull()
    expect(screen.getByText('done while you were away')).toBeTruthy()
  })

  test('rows added once the conversation is on screen rise in; the first batch, earlier messages and a confirmed bubble hold still', async () => {
    useStore.setState({ connected: true, hosts: [host('box')] })
    render(view())
    const first = [item.user('first question'), item.text('first reply'), item.end()]
    load(first)
    await flush()
    const rises = (text: string) => !!screen.getByText(text).closest('.animate-slide-up')
    expect(rises('first question')).toBe(false)
    expect(rises('first reply')).toBe(false)
    // typed at the keyboard: new to this screen
    act(() => emit({ t: 'chat.append', key: 'box:%1', items: [item.user('typed in tmux'), item.text('second reply')] }))
    expect(rises('typed in tmux')).toBe(true)
    expect(rises('second reply')).toBe(true)
    expect(rises('first question')).toBe(false)
    // older messages joining at the top were there before you looked
    act(() => emit({ t: 'chat.more', key: 'box:%1', items: [{ ...item.user('older'), seq: 0 }], hasMore: false }))
    expect(rises('older')).toBe(false)
    // sent from here: the bubble rises, and the message that takes its place doesn't move
    const at = Date.now()
    act(() => patchChat('box:%1', () => ({ pending: [{ id: 'p1', text: 'from here', status: 'sent', at }] })))
    expect(rises('from here')).toBe(true)
    act(() => {
      emit({ t: 'chat.info', key: 'box:%1', info: chatInfo({ sends: [{ id: 'p1', text: 'from here', at, state: 'delivered' }] }) })
      emit({ t: 'chat.append', key: 'box:%1', items: [item.user('from here')] })
    })
    expect(screen.getAllByText('from here')).toHaveLength(1)
    expect(rises('from here')).toBe(false)
  })

  test('Jump to latest is always there: hidden and inert at the bottom, shown once you read back', async () => {
    useStore.setState({ connected: true, hosts: [host('box')] })
    const { container } = render(view())
    load(longConversation(5))
    await flush()
    const jump = container.querySelector('[aria-label="Jump to latest"]') as HTMLElement
    expect(jump.hasAttribute('inert')).toBe(true)
    expect(jump.className).toContain('opacity-0')
    const el = container.querySelector('.overflow-y-auto') as HTMLElement
    Object.defineProperty(el, 'scrollHeight', { configurable: true, value: 5000 })
    Object.defineProperty(el, 'clientHeight', { configurable: true, value: 800 })
    Object.defineProperty(el, 'scrollTop', { configurable: true, value: 1000 })
    act(() => void el.dispatchEvent(new Event('scroll')))
    expect(jump.hasAttribute('inert')).toBe(false)
    expect(jump.className).toContain('opacity-100')
    expect(container.querySelector('[aria-label="Jump to latest"]')).toBe(jump)
  })

  test('coming back after a while preserves the reading position', async () => {
    useStore.setState({ connected: true, hosts: [host('box')] })
    const { container } = render(view())
    load(longConversation(5))
    await flush()
    const scroller = container.querySelector('.overflow-y-auto') as HTMLElement
    const to = spyOn(scroller, 'scrollTo')
    // reading back stops following
    scroller.dispatchEvent(new WheelEvent('wheel', { deltaY: -100 }))
    const hidden = (v: boolean) => {
      Object.defineProperty(document, 'hidden', { configurable: true, get: () => v })
      document.dispatchEvent(new Event('visibilitychange'))
    }
    const now = spyOn(Date, 'now')
    const t = Date.now()
    now.mockReturnValue(t)
    hidden(true)
    now.mockReturnValue(t + 60_000)
    hidden(false)
    await new Promise((r) => requestAnimationFrame(r))
    expect(to).not.toHaveBeenCalled()
    hidden(true)
    now.mockReturnValue(t + 60_000 + 3 * 3600_000)
    hidden(false)
    await new Promise((r) => requestAnimationFrame(r))
    expect(to).not.toHaveBeenCalled()
    now.mockRestore()
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => false })
  })
})

describe('a long question card', () => {
  // happy-dom has no layout, so this checks the shape that keeps the answers on screen (the
  // browser check is a Playwright run on phone sizes): every box from the chat column down to
  // the card may shrink, the question scrolls on its own, and the answers sit outside it
  test('fits the chat column, with the question scrolling and the answers outside it', async () => {
    useStore.setState({ connected: true, hosts: [host('box')] })
    const body = ['Allow reading these files?', ...Array.from({ length: 22 }, (_, i) => `• file-${i}: read it to answer the question.`), '', 'Do you want to proceed?']
    render(<ChatView host="box" pane="%1" agent="claude" onTerminal={() => {}} />)
    act(() => {
      emit({ t: 'chat.reset', key: 'box:%1', info: chatInfo(), items: [], hasMore: false })
      emit({ t: 'chat.screen', key: 'box:%1', screen: { working: false, width: 80, prompt: { body, options: [{ n: 1, label: 'Yes', selected: true }, { n: 2, label: 'No', selected: false }], multi: false } } })
    })
    await flush()
    const title = screen.getByText('Allow reading these files?')
    const card = title.closest('.animate-slide-up') as HTMLElement
    const scroller = title.closest('.overflow-y-auto') as HTMLElement
    expect(card.contains(scroller)).toBe(true)
    expect(scroller.textContent).toContain('file-21')

    const yes = screen.getByText('Yes').closest('button')!
    const cancel = screen.getByText('Cancel')
    expect(scroller.contains(yes)).toBe(false)
    expect(scroller.contains(cancel)).toBe(false)
    // Cancel never scrolls away; the choices scroll only when they alone don't fit
    expect(cancel.closest('.overflow-y-auto')).toBeNull()

    const column = card.closest('.flex-1.flex-col') as HTMLElement
    for (let el: HTMLElement | null = card; el && el !== column; el = el.parentElement) {
      expect(el.className).toContain('min-h-0')
      expect(el.className).toContain('flex-col')
    }
  })
})

describe('opened while the machine reconnects', () => {
  const view = () => <ChatView host="box" pane="%1" agent="claude" onTerminal={() => {}} />
  const asking = () =>
    host('box', { panes: [agentPane('%1', 'claude', { agent: { kind: 'claude', pid: 1, state: 'waiting', sessionId: 'current', waitingFor: 'Bash command: npm test', options: [{ n: 1, label: 'Yes' }, { n: 2, label: 'No' }] } })] })
  // the app's own first picture after a cold start: the machine connecting, what it was doing unknown
  const connecting = () => host('box', { status: 'connecting', panes: [agentPane('%1', 'claude', { agent: { kind: 'claude', pid: 1, state: 'unknown' } })] })

  test('says it is reconnecting, not offline, and keeps the question it was asking, held until it is back', async () => {
    const recovery = mockRecovery()
    useStore.setState({ connected: true, hosts: [asking()] })
    useStore.setState({ hosts: [connecting()] })
    render(view())
    act(() => emit({ t: 'chat.reset', key: 'box:%1', info: chatInfo({ sessionId: 'current' }), items: [item.user('run the tests')], hasMore: false }))
    await flush()
    expect(screen.getByText('Reconnecting to box…')).toBeTruthy()
    expect(screen.getByText('Reconnecting to box…').closest('[role="status"]')).toBeTruthy()
    expect(screen.queryByText(/is offline/)).toBeNull()
    expect(screen.getByText('Bash command: npm test')).toBeTruthy()
    const yes = () => screen.getByText('Yes').closest('button')!
    expect(yes().disabled).toBe(true)
    expect(screen.getByText('Cancel').closest('button')!.disabled).toBe(true)

    // back: the session's own screen takes over, and its answers work
    act(() => {
      useStore.setState({ hosts: [asking()] })
      emit({ t: 'chat.screen', key: 'box:%1', screen: { working: false, width: 80, prompt: { body: ['Bash command', '╌', 'npm test', '╌', 'Do you want to proceed?'], options: [{ n: 1, label: 'Yes', selected: true }, { n: 2, label: 'No', selected: false }], multi: false } } })
    })
    await flush()
    expect(screen.queryByText(/Reconnecting/)).toBeNull()
    expect(yes().disabled).toBe(false)
    recovery.mockRestore()
  })

  test('a machine still away after a while is called offline', async () => {
    const was = reconnect.graceMs
    reconnect.graceMs = 30
    try {
      useStore.setState({ connected: true, hosts: [connecting()] })
      render(view())
      act(() => emit({ t: 'chat.reset', key: 'box:%1', info: chatInfo(), items: [item.user('hello')], hasMore: false }))
      expect(screen.getByText('Reconnecting to box…')).toBeTruthy()
      await act(() => new Promise((r) => setTimeout(r, 60)))
      expect(screen.getByText(/box is offline/)).toBeTruthy()
    } finally {
      reconnect.graceMs = was
    }
  })

  test('once the machine is back, a question its screen no longer shows is gone', async () => {
    useStore.setState({ connected: true, hosts: [asking()] })
    useStore.setState({ hosts: [host('box', { panes: [agentPane('%1', 'claude', { agent: { kind: 'claude', pid: 1, state: 'idle', sessionId: 'current' } })] })] })
    render(view())
    act(() => emit({ t: 'chat.reset', key: 'box:%1', info: chatInfo(), items: [], hasMore: false }))
    await flush()
    expect(screen.queryByText('Bash command: npm test')).toBeNull()
    // the composer fades back into the card's place
    expect(screen.getByRole('textbox', { name: /Message/ }).closest('.animate-fade-in')).not.toBeNull()
  })
})

describe('a terminal-first agent', () => {
  const view = () => <ChatView host="box" pane="%1" agent="pi" onTerminal={() => {}} />

  test('points to the terminal at once, without waiting on a conversation the hub never loads', async () => {
    useStore.setState({ connected: true, hosts: [host('box', { panes: [agentPane('%1', 'pi')] })] })
    render(view())
    expect(screen.getByText('Pi runs in the terminal')).toBeTruthy()
    expect(screen.queryByText(/Loading the conversation/)).toBeNull()
    // the hub's first word on a pane it has read nothing from says it isn't running; the pane knows better
    act(() => emit({ t: 'chat.info', key: 'box:%1', info: chatInfo({ running: false }) }))
    expect(screen.getByText('Pi runs in the terminal')).toBeTruthy()
  })

  test('once it has quit, the pane offers to start an agent again', async () => {
    useStore.setState({ connected: true, hosts: [host('box', { panes: [agentPane('%1', 'pi', { agent: undefined })] })] })
    render(view())
    expect(screen.getByText('No agent is running in this pane')).toBeTruthy()
  })
})
