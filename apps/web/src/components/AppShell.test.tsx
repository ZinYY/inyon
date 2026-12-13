import { beforeEach, expect, test } from 'bun:test'
import { fireEvent, screen, within } from '@testing-library/react'
import { MemoryRouter, Route, Routes } from 'react-router-dom'
import { AppShell, useOpenSidebar } from './AppShell.tsx'
import { useStore } from '../lib/store.ts'
import { host, agentPane } from '../test/fixtures.ts'
import { renderSettled as render } from '../test/render.tsx'
import { backHandled } from '../lib/back.ts'

function Overview() { const open = useOpenSidebar(); return <button onClick={open}>Open mobile sidebar</button> }
const shell = (path = '/') => render(<MemoryRouter initialEntries={[path]}><Routes><Route element={<AppShell />}><Route path="/" element={<Overview />} /><Route path="*" element={<p>Session content</p>} /></Route></Routes></MemoryRouter>)
beforeEach(() => {
  localStorage.removeItem('inyon.sidebarCollapsed')
  useStore.setState({ hosts: [host('studio', { agents: ['devin', 'codex'], panes: [agentPane('%1', 'codex', { title: 'San Diego walk' })] }), host('laptop', { panes: [] })], connected: true, hostsLoaded: true })
})
test('collapse preserves reachable computers and sessions, and persists across navigation and remount', async () => {
  let view = await shell()
  fireEvent.click(screen.getByRole('button', { name: 'Collapse sidebar' }))
  const rail = screen.getByRole('complementary', { name: 'Collapsed sidebar' })
  expect(within(rail).getByRole('link', { name: 'laptop' }).getAttribute('href')).toBe('/machines/laptop')
  expect(within(rail).getByRole('link', { name: /Native conversations/ }).getAttribute('href')).toBe('/m/studio/native')
  fireEvent.click(within(rail).getByRole('link', { name: /San Diego walk/ }))
  expect(screen.getByText('Session content')).toBeTruthy()
  expect(screen.getByRole('button', { name: 'Expand sidebar' })).toBeTruthy()
  view.unmount(); view = await shell()
  expect(screen.getByRole('button', { name: 'Expand sidebar' })).toBeTruthy()
  fireEvent.click(screen.getByRole('button', { name: 'Expand sidebar' }))
  expect(screen.getByRole('button', { name: 'Collapse sidebar' })).toBeTruthy()
  expect(localStorage.getItem('inyon.sidebarCollapsed')).toBe('false')
})
test('mobile overlay closes on backdrop, Escape, back, and selection without altering desktop preference', async () => {
  localStorage.setItem('inyon.sidebarCollapsed', 'true')
  await shell()
  const open = () => fireEvent.click(screen.getByText('Open mobile sidebar'))
  open()
  expect(screen.getByRole('dialog', { name: 'Navigation' })).toBeTruthy()
  expect(document.querySelector('main')?.hasAttribute('inert')).toBe(true)
  fireEvent.click(screen.getByRole('button', { name: 'Close sidebar backdrop' }))
  expect(screen.queryByRole('dialog')).toBeNull()
  open(); fireEvent.keyDown(document, { key: 'Escape' })
  expect(screen.queryByRole('dialog')).toBeNull()
  open(); fireEvent.click(screen.getByRole('button', { name: 'Close sidebar' }))
  expect(screen.queryByRole('dialog')).toBeNull()
  open()
  // Native Android back uses the same overlay close action.
  const { act } = await import('@testing-library/react')
  act(() => { expect(backHandled()).toBe(true) })
  expect(screen.queryByRole('dialog')).toBeNull()
  open(); fireEvent.click(within(screen.getByRole('dialog')).getByRole('link', { name: /San Diego walk/ }))
  expect(screen.queryByRole('dialog')).toBeNull()
  expect(document.querySelector('main')?.hasAttribute('inert')).toBe(false)
  expect(screen.getByText('Session content')).toBeTruthy()
  expect(localStorage.getItem('inyon.sidebarCollapsed')).toBe('true')
})
