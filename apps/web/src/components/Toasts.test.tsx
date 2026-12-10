import { expect, test } from 'bun:test'
import { act, render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router-dom'
import { Toasts } from './Toasts.tsx'
import { toast, useStore } from '../lib/store.ts'

test('dismiss removes a toast from the screen immediately without an exit animation', async () => {
  render(<MemoryRouter><Toasts /></MemoryRouter>)
  act(() => toast({ title: 'Saved', tone: 'success' }))
  await userEvent.click(screen.getByRole('button', { name: 'Dismiss' }))
  expect(useStore.getState().toasts).toEqual([])
  expect(screen.queryByText('Saved')).toBeNull()
  expect(screen.queryByRole('status')).toBeNull()
})

test('closing the middle and first of several notices leaves only the remaining cards in order', async () => {
  render(<MemoryRouter><Toasts /></MemoryRouter>)
  act(() => {
    toast({ title: 'First', tone: 'info' })
    toast({ title: 'Second', tone: 'info' })
    toast({ title: 'Third', tone: 'info' })
  })
  const card = (title: string) => screen.getByText(title).closest('[role="status"]') as HTMLElement
  const stack = card('Second').parentElement!
  await userEvent.click(within(card('Second')).getByRole('button', { name: 'Dismiss' }))
  expect(screen.queryByText('Second')).toBeNull()
  expect([...stack.children]).toEqual([card('First'), card('Third')])
  await userEvent.click(within(card('First')).getByRole('button', { name: 'Dismiss' }))
  expect(screen.queryByText('First')).toBeNull()
  expect([...stack.children]).toEqual([card('Third')])
  act(() => useStore.getState().dismiss(useStore.getState().toasts[0].id))
  expect(stack.children).toHaveLength(0)
})
