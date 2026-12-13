import { beforeEach, describe, expect, test } from 'bun:test'
import { fireEvent, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router-dom'
import type { HostState } from '@inyon/protocol'
import { SessionTree, TREE_SEARCH_FROM } from './SessionTree.tsx'
import { agentPane, host, pane } from '../test/fixtures.ts'
import { flush, renderSettled as render } from '../test/render.tsx'
import { ContextMenuHost } from './ui/ContextMenu.tsx'
import { ActionSheets } from './menus.tsx'
import { api, emit } from '../test/fakes.ts'

const machine = (id: string, titles: string[], more: Partial<HostState> = {}) =>
  host(id, { ...more, panes: titles.map((t, i) => (t === 'zsh' ? pane(`%${i}`) : agentPane(`%${i}`, 'claude', { title: t }))) })

const tree = (hosts: HostState[]) => render(<MemoryRouter><SessionTree hosts={hosts} /></MemoryRouter>)
const heading = (name: RegExp) => screen.getByRole('button', { name })

beforeEach(() => localStorage.clear())

describe('the sidebar session tree', () => {
  test('MacBook and Mac mini expose saved Native conversations without a running CLI', async () => {
    await tree([host('mac', { agents: ['devin'], panes: [] }), host('mac-mini', { agents: ['devin'], panes: [] })])
    expect(screen.getAllByRole('link', { name: /Native conversations/ }).map((l) => l.getAttribute('href'))).toEqual(['/m/mac/native', '/m/mac-mini/native'])
  })

  test('Devin history remains searchable beside regular terminal sessions', async () => {
    const many = Array.from({ length: TREE_SEARCH_FROM + 1 }, (_, i) => `Task ${i}`)
    await tree([machine('box', many), host('mac-mini', { agents: ['devin'], panes: [] })])
    fireEvent.change(screen.getByRole('searchbox', { name: 'Filter sessions' }), { target: { value: 'Devin' } })
    expect(screen.getAllByRole('link').map((l) => l.getAttribute('href'))).toEqual(['/m/mac-mini/native'])
  })

  test('groups by machine, then tmux session, with each pane’s window', async () => {
    await tree([machine('box', ['Fix the login test', 'zsh']), machine('laptop', ['Write the docs'], { machineKind: 'laptop' })])
    expect(heading(/ box /).getAttribute('aria-expanded')).toBe('true')
    expect(screen.getAllByRole('button', { name: /^main/ })).toHaveLength(2)
    const login = screen.getByRole('link', { name: /Fix the login test/ })
    expect(login.getAttribute('title')).toBe('box · main:0')
    expect(within(login).getByText(':0')).toBeTruthy()
    expect(screen.getByRole('link', { name: /zsh/ })).toBeTruthy()
    expect(screen.getByRole('img', { name: 'Laptop' })).toBeTruthy()
  })

  test('one machine leaves its level out', async () => {
    await tree([machine('box', ['Fix the login test'])])
    expect(screen.queryByRole('button', { name: / box / })).toBeNull()
    expect(heading(/^main/)).toBeTruthy()
  })

  test('a folded machine stays folded next time, and still shows that something waits', async () => {
    const user = userEvent.setup()
    const hosts = [machine('box', ['Fix the login test']), machine('laptop', ['Write the docs'])]
    hosts[0].sessions[0].windows[0].panes[0].agent!.state = 'waiting'
    const r = await tree(hosts)
    await user.click(heading(/ box /))
    expect(heading(/ box /).getAttribute('aria-expanded')).toBe('false')
    expect(screen.getByLabelText('1 waiting for you')).toBeTruthy()
    r.unmount()
    await tree(hosts)
    expect(heading(/ box /).getAttribute('aria-expanded')).toBe('false')
    expect(heading(/ laptop /).getAttribute('aria-expanded')).toBe('true')
  })

  test('with many panes a filter searches every group, folded ones too', async () => {
    const user = userEvent.setup()
    const many = Array.from({ length: TREE_SEARCH_FROM }, (_, i) => `Task ${i}`)
    await tree([machine('box', many), machine('laptop', ['Fix the login test'])])
    await user.click(heading(/ laptop /))
    await user.type(screen.getByRole('searchbox', { name: 'Filter sessions' }), 'login')
    expect(screen.getAllByRole('link').map((a) => a.textContent)).toEqual([expect.stringContaining('Fix the login test')])
    expect(heading(/ laptop /).getAttribute('aria-expanded')).toBe('true')
    await user.clear(screen.getByRole('searchbox'))
    await user.type(screen.getByRole('searchbox'), 'zzz')
    expect(screen.getByText('Nothing matches')).toBeTruthy()
  })

  test('few panes, no filter box', async () => {
    await tree([machine('box', ['One', 'Two'])])
    expect(screen.queryByRole('searchbox')).toBeNull()
  })

  // a laptop's only tmux session was called "0", and nothing in the app could rename it
  test('a tmux session heading renames that tmux session on its machine', async () => {
    const user = userEvent.setup()
    await render(
      <MemoryRouter>
        <SessionTree hosts={[machine('box', ['Fix the login test']), machine('laptop', ['Write the docs'])]} />
        <ActionSheets />
        <ContextMenuHost />
      </MemoryRouter>,
    )
    fireEvent.contextMenu(screen.getAllByRole('button', { name: /^main/ })[1]!, { clientX: 10, clientY: 10 })
    expect(screen.getAllByRole('menuitem').map((b) => b.textContent)).toEqual(['Rename tmux session…', 'Copy tmux name'])
    await user.click(screen.getByRole('menuitem', { name: 'Rename tmux session…' }))
    const dialog = screen.getByRole('dialog', { name: 'Rename tmux session' })
    expect(within(dialog).queryByText('Use automatic name')).toBeNull()
    const input = within(dialog).getByRole('textbox') as HTMLInputElement
    expect(input.value).toBe('main')
    await user.clear(input)
    await user.type(input, 'experiment')
    await user.click(within(dialog).getByText('Save'))
    await flush()
    expect(api.renameTmuxSession.mock.calls.at(-1)).toEqual(['laptop', '$1', 'experiment'])
  })
})


test('muted sidebar rows keep their status and expose Unmute on right click', async () => {
  const hosts = [machine('box', ['San Diego'])]
  emit({ t: 'overview', hosts, organize: { v: 2, sessions: [{ id: 's-mute', host: 'box', pane: '%0', live: true, seen: 1, muted: true }], projects: [], groups: [], spaces: [] } })
  await render(<MemoryRouter><SessionTree hosts={hosts} /><ContextMenuHost /></MemoryRouter>)
  const row = screen.getByRole('link', { name: /San Diego/ })
  expect(within(row).getByLabelText('Muted')).toBeTruthy()
  fireEvent.contextMenu(row, { clientX: 20, clientY: 20 })
  await userEvent.click(screen.getByRole('menuitem', { name: 'Unmute' }))
  expect(api.organize).toHaveBeenCalledWith('box', '%0', { muted: false })
  emit({ t: 'overview', hosts: [] })
})

test('machine sidebar heading has its own mute menu and icon while keeping sessions readable', async () => {
  const hosts = [machine('box', ['San Diego']), machine('laptop', ['Balboa Park'])]
  const organize = { v: 2, sessions: [], projects: [], groups: [], spaces: [], mutedHosts: ['box'] }
  emit({ t: 'overview', hosts, organize })
  await render(<MemoryRouter><SessionTree hosts={hosts} /><ContextMenuHost /></MemoryRouter>)
  const row = screen.getByRole('button', { name: /box/ })
  expect(within(row).getByLabelText('Machine muted')).toBeTruthy()
  expect(screen.getByRole('link', { name: /San Diego/ })).toBeTruthy()
  fireEvent.contextMenu(row, { clientX: 20, clientY: 20 })
  await userEvent.click(screen.getByRole('menuitem', { name: 'Unmute' }))
  expect(api.muteMachine).toHaveBeenLastCalledWith('box', false)
  emit({ t: 'overview', hosts: [] })
})
