import { beforeEach, describe, expect, test, jest } from 'bun:test'
import { act, fireEvent, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { Link, MemoryRouter, Route, Routes, useNavigate } from 'react-router-dom'
import { Home } from './Home.tsx'
import { useStore } from '../lib/store.ts'
import { api, emit, setSocketUp } from '../test/fakes.ts'
import { agentPane, host } from '../test/fixtures.ts'
import { flush, renderSettled as render } from '../test/render.tsx'

const asking = (id = '%1', title = 'Failing tests') =>
  agentPane(id, 'claude', { title, agent: { kind: 'claude', pid: 1, state: 'waiting', waitingFor: 'Bash command: npm test', options: [{ n: 1, label: 'Yes' }, { n: 2, label: 'No' }] } })

const home = () =>
  render(
    <MemoryRouter>
      <Routes>
        <Route path="/" element={<Home />} />
        <Route path="/m/:host/p/:pane" element={<p>chat open</p>} />
      </Routes>
    </MemoryRouter>,
  )

beforeEach(() => useStore.setState({ hostsLoaded: true, toasts: [], connected: true }))

test('Devin library follows passive working and idle state without stale activity after reconnect', async () => {
  const machine = host('laptop', { agents: ['devin'], panes: [] })
  useStore.setState({ hosts: [machine] })
  await home()
  const card = () => screen.getByRole('link', { name: /Native conversations/ })
  expect(card().textContent).toContain('Checking')
  const session = { id: 'park', title: 'San Diego', state: 'working' as const, updated: 1, pane: null, completion: null, body: null }
  act(() => emit({ t: 'native.status', host: 'laptop', online: true, sessions: [session] }))
  expect(card().textContent).toContain('Working')
  expect(card().textContent).toContain('1 working')
  act(() => emit({ t: 'native.status', host: 'laptop', online: true, sessions: [{ ...session, state: 'idle' }] }))
  expect(card().textContent).toContain('Idle')
  act(() => setSocketUp(false))
  expect(card().textContent).toContain('Checking')
  act(() => { setSocketUp(true); emit({ t: 'native.status', host: 'laptop', online: false, sessions: [] }) })
  expect(card().textContent).toContain('Status unavailable')
  act(() => useStore.setState({ hosts: [{ ...machine, status: 'error' }] }))
  expect(card().textContent).toContain('Offline')
})

test('Overview keeps the Devin library under its machine even without a tmux CLI', async () => {
  useStore.setState({ hosts: [host('laptop', { config: { id: 'laptop', name: 'My MacBook', kind: 'ssh' }, agents: ['devin'], panes: [] })] })
  await home()
  expect(screen.getByRole('link', { name: /Native conversations/ }).getAttribute('href')).toBe('/m/laptop/native')
  expect(screen.getAllByText('My MacBook').length).toBeGreaterThan(0)
})

test('Working includes only native libraries with current or recent work', async () => {
  const now = Date.now()
  const row = { id: 'park', title: 'San Diego', state: 'idle' as const, updated: 1, pane: null, completion: null, body: null }
  useStore.setState({ hosts: [host('mac', { agents: ['devin'], panes: [] }), host('mac-mini', { agents: ['devin'], panes: [] }), host('box', { panes: [1, 2, 3, 4].map((n) => agentPane(`%${n}`, 'codex')) })] })
  emit({ t: 'native.status', host: 'mac', online: true, sessions: [{ ...row, lastWorkingAt: now }] })
  emit({ t: 'native.status', host: 'mac-mini', online: true, sessions: [row] })
  await home()
  await userEvent.click(screen.getByRole('radio', { name: 'Working' }))
  expect(screen.getAllByRole('link', { name: /Native conversations/ }).map((l) => l.getAttribute('href'))).toEqual(['/m/mac/native'])
  expect(screen.getByRole('link', { name: /Native conversations/ }).textContent).toContain('Idle')
  act(() => emit({ t: 'native.status', host: 'mac-mini', online: true, sessions: [{ ...row, state: 'working' }] }))
  expect(screen.getAllByRole('link', { name: /Native conversations/ })).toHaveLength(2)
})

test('recent idle tmux and native cards expire without another server update and survive reload', async () => {
  const now = Date.now()
  localStorage.setItem('inyon.overview.filter', 'working')
  const recent = agentPane('%1', 'codex', { title: 'San Diego walk', agent: { kind: 'codex', pid: 1, state: 'idle', lastWorkingAt: now } })
  useStore.setState({ hosts: [host('mac', { agents: ['devin'], panes: [recent] })] })
  emit({ t: 'native.status', host: 'mac', online: true, sessions: [{ id: 'park', title: 'San Diego', state: 'idle', lastWorkingAt: now, updated: 1, pane: null, completion: null, body: null }] })
  const first = await home()
  expect(screen.getByRole('link', { name: 'San Diego walk' })).toBeTruthy()
  first.unmount()
  jest.useFakeTimers()
  try {
    // Use synchronous render while the fake clock owns expiry timers.
    const { render: mount } = await import('@testing-library/react')
    mount(<MemoryRouter><Home /></MemoryRouter>)
    expect(screen.getByRole('link', { name: 'San Diego walk' })).toBeTruthy()
    expect(screen.getByRole('link', { name: /Native conversations/ })).toBeTruthy()
    act(() => jest.advanceTimersByTime(599_000))
    expect(screen.getByRole('link', { name: 'San Diego walk' })).toBeTruthy()
    act(() => jest.advanceTimersByTime(2_000))
    expect(screen.queryByRole('link', { name: 'San Diego walk' })).toBeNull()
    expect(screen.queryByRole('link', { name: /Native conversations/ })).toBeNull()
  } finally { jest.useRealTimers() }
})

test('existing Android and browser native notice links open the machine library without an operate hint', async () => {
  await render(<MemoryRouter initialEntries={['/?native=my%20mac&session=park']}><Routes>
    <Route path="/" element={<Home />} />
    <Route path="/m/:host/native" element={<p>Native machine library</p>} />
  </Routes></MemoryRouter>)
  expect(screen.getByText('Native machine library')).toBeTruthy()
  expect(useStore.getState().toasts).toHaveLength(0)
})

describe('agent sessions', () => {
  test('Working and Recent survive browser Back, the Overview link and a fresh mount', async () => {
    function Session() {
      const navigate = useNavigate()
      return <><button onClick={() => navigate(-1)}>Back</button><Link to="/">Overview</Link></>
    }
    const busy = agentPane('%1', 'codex', { title: 'Busy task', agent: { kind: 'codex', pid: 1, state: 'working' } })
    const idle = agentPane('%2', 'codex', { title: 'Idle task', agent: { kind: 'codex', pid: 2, state: 'idle' } })
    useStore.setState({ hosts: [host('box', { panes: [busy, idle, asking('%3'), asking('%4')] })] })
    const { unmount } = await render(<MemoryRouter><Routes>
      <Route path="/" element={<Home />} />
      <Route path="/m/:host/p/:pane" element={<Session />} />
    </Routes></MemoryRouter>)
    await userEvent.click(screen.getByRole('radio', { name: 'Working' }))
    await waitFor(() => expect(!!screen.queryByRole('link', { name: 'Idle task' })).toBe(false))
    await userEvent.click(screen.getByRole('link', { name: 'Busy task' }))
    await userEvent.click(screen.getByRole('button', { name: 'Back' }))
    expect(screen.getByRole('radio', { name: 'Working' }).getAttribute('aria-checked')).toBe('true')
    expect(!!screen.queryByRole('link', { name: 'Idle task' })).toBe(false)
    await userEvent.click(screen.getByRole('radio', { name: 'Recent' }))
    await userEvent.click(screen.getByRole('link', { name: 'Idle task' }))
    await userEvent.click(screen.getByRole('link', { name: 'Overview' }))
    expect(screen.getByRole('radio', { name: 'Recent' }).getAttribute('aria-checked')).toBe('true')
    expect(!!screen.queryByRole('link', { name: 'Busy task' })).toBe(true)
    unmount()
    const fresh = await home()
    expect(screen.getByRole('radio', { name: 'Recent' }).getAttribute('aria-checked')).toBe('true')
    // When sessions disappear, the active filter must remain visible and removable.
    act(() => useStore.setState({ hosts: [host('box', { panes: [busy] })] }))
    await userEvent.click(screen.getByRole('radio', { name: 'All' }))
    expect(screen.getByRole('link', { name: 'Busy task' })).toBeTruthy()
    fresh.unmount()
    await home()
    expect(screen.getByRole('link', { name: 'Busy task' })).toBeTruthy()
  })

  test('returning from a session restores the Overview position, including after data reloads', async () => {
    function Session() {
      const navigate = useNavigate()
      return <><button onClick={() => navigate(-1)}>Back</button><Link to="/">Overview</Link></>
    }
    useStore.setState({ hosts: [host('box', { panes: [asking()] })] })
    await render(<MemoryRouter><Routes>
      <Route path="/" element={<Home />} />
      <Route path="/m/:host/p/:pane" element={<Session />} />
    </Routes></MemoryRouter>)
    const scrollBox = () => screen.getByRole('heading', { name: 'Overview' }).closest('.overscroll-y-contain') as HTMLDivElement
    scrollBox().scrollTop = 980
    fireEvent.scroll(scrollBox())
    await userEvent.click(screen.getByRole('link', { name: 'Failing tests' }))
    await userEvent.click(screen.getByRole('button', { name: 'Back' }))
    expect(scrollBox().scrollTop).toBe(980)
    scrollBox().scrollTop = 640
    fireEvent.scroll(scrollBox())
    await userEvent.click(screen.getByRole('link', { name: 'Failing tests' }))
    act(() => useStore.setState({ hostsLoaded: false }))
    await userEvent.click(screen.getByRole('link', { name: 'Overview' }))
    act(() => useStore.setState({ hostsLoaded: true }))
    expect(scrollBox().scrollTop).toBe(640)
    act(() => useStore.setState({ hosts: [host('box', { panes: [asking()] })] }))
    expect(scrollBox().scrollTop).toBe(640)
  })

  // a Needs-you section above the list grew and shrank as agents asked, moving every card under the pointer
  test('a session that asks something answers from its own card, in its own place', async () => {
    useStore.setState({ hosts: [host('box', { panes: [agentPane('%2', 'claude', { title: 'Write docs' }), asking('%3')] })] })
    await home()
    // shown once, as its card, not again in a section of its own
    expect(screen.getAllByText('Failing tests')).toHaveLength(1)
    const titles = () => screen.getAllByRole('link').map((l) => l.getAttribute('aria-label')).filter(Boolean)
    expect(titles()).toEqual(['Write docs', 'Failing tests'])
    await userEvent.click(screen.getByRole('button', { name: 'Yes' }))
    expect(api.answer).toHaveBeenCalledWith('box', '%3', 1)
    // the agent moves on: the same two cards, in the same order
    await act(() => useStore.setState({ hosts: [host('box', { panes: [agentPane('%2', 'claude', { title: 'Write docs' }), agentPane('%3', 'claude', { title: 'Failing tests' })] })] }))
    expect(titles()).toEqual(['Write docs', 'Failing tests'])
  })

  test('Show brings the session that needs you into view and puts the focus on its answer', async () => {
    useStore.setState({ hosts: [host('box', { panes: [agentPane('%2', 'claude', { title: 'Write docs' }), asking('%3')] })] })
    await home()
    expect(screen.getByText('1 session needs you: main (box).')).toBeTruthy()
    const into: Element[] = []
    const was = Element.prototype.scrollIntoView
    Element.prototype.scrollIntoView = function () { into.push(this) }
    try {
      await userEvent.click(screen.getByRole('button', { name: 'Show' }))
    } finally {
      Element.prototype.scrollIntoView = was
    }
    expect(into[0]?.textContent).toContain('Failing tests')
    expect(document.activeElement?.textContent).toBe('Yes')
  })

  test("a waiting session's name opens its chat", async () => {
    useStore.setState({ hosts: [host('box', { panes: [asking()] })] })
    await home()
    await userEvent.click(screen.getByRole('link', { name: 'Failing tests' }))
    expect(screen.getByText('chat open')).toBeTruthy()
  })
})

describe('turning the integration on from the overview', () => {
  const off = () => host('box', { integration: 'missing' })

  test('the card keeps a spinner until the machine answers, then says it is on', async () => {
    let done!: () => void
    api.integration.mockImplementationOnce(() => new Promise<any>((r) => (done = () => r({ ok: true }))))
    useStore.setState({ hosts: [off()] })
    await home()
    await userEvent.click(screen.getByRole('button', { name: 'Turn on' }))
    expect(api.integration).toHaveBeenCalledWith('box', true)
    // the hub reports the new state before the request returns: the card stays, busy
    act(() => useStore.setState({ hosts: [host('box', { integration: 'installed' })] }))
    const button = screen.getByRole('button', { name: /Turning on/ }) as HTMLButtonElement
    expect(button.disabled).toBe(true)
    expect(screen.getByText(/turn on the integration for live usage limits/)).toBeTruthy()
    done()
    await flush()
    expect(screen.queryByRole('button', { name: /Turn/ })).toBeNull()
    expect(useStore.getState().toasts.map((t) => [t.title, t.tone])).toEqual([['Claude integration on', 'success']])
  })

  test('a failure says so, and the card stays to try again', async () => {
    api.integration.mockImplementationOnce(async () => {
      throw new Error('settings.json is not valid JSON')
    })
    useStore.setState({ hosts: [off()] })
    await home()
    await userEvent.click(screen.getByRole('button', { name: 'Turn on' }))
    await flush()
    expect(useStore.getState().toasts.map((t) => [t.title, t.body, t.tone])).toEqual([['Could not turn on the integration', 'settings.json is not valid JSON', 'error']])
    expect(screen.getByRole('button', { name: 'Turn on' })).toBeTruthy()
  })
})

test('machine header actions mute without folding and right click unmutes with a visible icon', async () => {
  const hosts = [host('box', { panes: [agentPane('%1', 'codex')] }), host('laptop', { panes: [agentPane('%2', 'claude')] })]
  const organize = { v: 2, sessions: [], projects: [], groups: [], spaces: [] }
  emit({ t: 'overview', hosts, organize })
  const { ContextMenuHost } = await import('../components/ui/ContextMenu.tsx')
  await render(<MemoryRouter><Home /><ContextMenuHost /></MemoryRouter>)
  const all = screen.queryByRole('radio', { name: 'All' })
  if (all) await userEvent.click(all)
  const actions = screen.getByRole('button', { name: 'Actions for box' })
  const heading = screen.getByRole('button', { name: /box.*[0-9]$/ })
  const expanded = heading.getAttribute('aria-expanded')
  await userEvent.click(actions)
  await userEvent.click(screen.getByRole('menuitem', { name: 'Mute' }))
  expect(api.muteMachine).toHaveBeenLastCalledWith('box', true)
  expect(heading.getAttribute('aria-expanded')).toBe(expanded)
  await act(() => emit({ t: 'overview', hosts, organize: { ...organize, mutedHosts: ['box'] } }))
  expect(heading.querySelector('[aria-label="Machine muted"]')).toBeTruthy()
  fireEvent.contextMenu(heading, { clientX: 40, clientY: 40 })
  await userEvent.click(screen.getByRole('menuitem', { name: 'Unmute' }))
  expect(api.muteMachine).toHaveBeenLastCalledWith('box', false)
  expect(heading.getAttribute('aria-expanded')).toBe(expanded)
  await act(() => emit({ t: 'overview', hosts, organize }))
  expect(heading.querySelector('[aria-label="Machine muted"]')).toBeNull()
  emit({ t: 'overview', hosts: [] })
})

test('Overview attention counts ignore muted machines and sessions but cards keep their real state', async () => {
  const busy = agentPane('%1', 'codex', { title: 'San Diego walk', agent: { kind: 'codex', pid: 1, state: 'working' } })
  const waiting = asking('%2', 'Pick a park')
  const hosts = [host('box', { panes: [busy] }), host('laptop', { panes: [waiting] })]
  const organize = { v: 2, sessions: [], projects: [], groups: [], spaces: [] }
  emit({ t: 'overview', hosts, organize })
  await home()
  expect(screen.getByText('1 session needs you: main (laptop).')).toBeTruthy()
  await act(() => emit({ t: 'overview', hosts, organize: { ...organize, mutedHosts: ['laptop'] } }))
  expect(screen.getByText('1 session is working: main (box).')).toBeTruthy()
  expect(screen.queryByRole('button', { name: 'Show' })).toBeNull()
  expect(screen.getByRole('link', { name: 'Pick a park' })).toBeTruthy()
  expect(document.querySelectorAll('[data-waiting]')).toHaveLength(0)
  const individual = { id: 'mute-walk', host: 'box', pane: '%1', live: true, seen: 1, muted: true }
  await act(() => emit({ t: 'overview', hosts, organize: { ...organize, mutedHosts: ['laptop'], sessions: [individual] } }))
  expect(screen.getByText('All quiet. No unmuted sessions are active.')).toBeTruthy()
  expect(screen.getByRole('link', { name: 'San Diego walk' })).toBeTruthy()
  await act(() => emit({ t: 'overview', hosts, organize }))
  expect(screen.getByText('1 session needs you: main (laptop).')).toBeTruthy()
  expect(document.querySelectorAll('[data-waiting]')).toHaveLength(1)
  await act(() => emit({ t: 'overview', hosts: [] }))
})


test('Overview names the working tmux and native conversations and updates names with mute', async () => {
  const machine = host('mac', { config: { id: 'mac', name: 'Test Mac', kind: 'ssh' }, os: 'Darwin', panes: [agentPane('%1', 'codex', { title: 'A different chat title', agent: { kind: 'codex', pid: 1, state: 'working', sessionId: 'terminal' } })] })
  machine.sessions[0]!.name = 'inyon'
  const organize = { v: 2, sessions: [], projects: [], groups: [], spaces: [] }
  emit({ t: 'overview', hosts: [machine], organize })
  emit({ t: 'native.status', host: 'mac', online: true, sessions: [
    { id: 'app', agent: 'devin', title: 'San Diego', state: 'working', updated: 1, pane: null, completion: null, body: null },
    { id: 'terminal', agent: 'codex', title: 'San Diego', state: 'working', updated: 1, pane: '%1', completion: null, body: null },
  ] })
  await home()
  expect(screen.getByText('2 sessions are working: inyon (Test Mac), Devin (Test Mac).')).toBeTruthy()
  await act(() => emit({ t: 'overview', hosts: [machine], organize: { ...organize, mutedNativeHosts: ['mac'] } }))
  expect(screen.getByText('1 session is working: inyon (Test Mac).')).toBeTruthy()
  await act(() => emit({ t: 'overview', hosts: [machine], organize: { ...organize, mutedHosts: ['mac'] } }))
  expect(screen.getByText('All quiet. No unmuted sessions are active.')).toBeTruthy()
})


test('Recent orders across machines, holds positions during live updates, and reorders on refresh', async () => {
  localStorage.setItem('inyon.overview.filter', 'idle') // migrate saved old filter
  const task = (id: string, title: string, at: number) => agentPane(id, 'codex', { title, agent: { kind: 'codex', pid: 1, state: 'idle', lastWorkingAt: at } })
  const a = host('a', { panes: [task('%1', 'San Diego beach', 1000), task('%2', 'San Diego park', 4000)] })
  const b = host('b', { panes: [task('%3', 'San Diego walk', 2000)] })
  useStore.setState({ hosts: [a, b] })
  await home()
  expect(screen.getByRole('radio', { name: 'Recent' }).getAttribute('aria-checked')).toBe('true')
  expect(screen.queryByRole('radio', { name: 'Idle' })).toBeNull()
  const titles = () => screen.getAllByRole('link').map((l) => l.getAttribute('aria-label')).filter(Boolean)
  expect(titles()).toEqual(['San Diego park', 'San Diego walk', 'San Diego beach'])
  act(() => useStore.setState({ hosts: [a, host('b', { panes: [task('%3', 'San Diego walk', 5000)] })] }))
  expect(titles()).toEqual(['San Diego park', 'San Diego walk', 'San Diego beach'])
  await userEvent.click(screen.getByRole('button', { name: 'Refresh' }))
  await waitFor(() => expect(titles()).toEqual(['San Diego walk', 'San Diego park', 'San Diego beach']))
  await userEvent.click(screen.getByRole('link', { name: 'San Diego walk' }))
  expect(screen.getByText('chat open')).toBeTruthy()
})
