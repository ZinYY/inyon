import { expect, test } from 'bun:test'
import { act, fireEvent, screen } from '@testing-library/react'
import { MemoryRouter, Route, Routes } from 'react-router-dom'
import { NativeConversations, NATIVE_MESSAGE } from './NativeConversations.tsx'
import { useStore } from '../lib/store.ts'
import { host } from '../test/fixtures.ts'
import { emit } from '../test/fakes.ts'
import { renderSettled as render } from '../test/render.tsx'
const row = { id: 'park', agent: 'codex' as const, title: 'San Diego itinerary', state: 'working' as const, updated: 100, pane: null, completion: null, body: 'Balboa Park' }
const open = () => render(<MemoryRouter initialEntries={['/m/mac/native']}><Routes><Route path="/m/:host/native" element={<NativeConversations />} /></Routes></MemoryRouter>)
test('an initial working snapshot is sufficient after reconnect and native cards never open a chat', async () => {
  useStore.setState({ hosts: [host('mac')], connected: true, devin: {}, toasts: [] })
  await open()
  act(() => emit({ t: 'native.status', host: 'mac', online: true, sessions: [row] }))
  const card = screen.getByRole('button', { name: /Codex Working San Diego itinerary/ })
  fireEvent.click(card)
  expect(useStore.getState().toasts.at(-1)?.body).toBe(NATIVE_MESSAGE)
  act(() => emit({ t: 'native.status', host: 'mac', online: false, sessions: [] }))
  expect(screen.queryByRole('button', { name: /Codex Working/ })).toBeNull()
  act(() => emit({ t: 'native.status', host: 'mac', online: true, sessions: [row] }))
  expect(screen.getByRole('button', { name: /Codex Working/ })).toBeTruthy()
})
test('previous notifications remain compact, bounded at thirty and readable while offline', async () => {
  const history = Array.from({ length: 35 }, (_, i) => ({ ...row, state: 'idle' as const, completion: String(i), title: `San Diego ${i}` }))
  useStore.setState({ hosts: [host('mac')], connected: false, devin: { mac: { t: 'native.status', host: 'mac', online: false, sessions: [], history } } })
  await open()
  expect(screen.getAllByRole('button', { name: /Codex Finished/ })).toHaveLength(30)
  fireEvent.click(screen.getAllByRole('button', { name: /Codex Finished/ })[0]!)
  expect(useStore.getState().toasts.at(-1)?.body).toBe(NATIVE_MESSAGE)
})
