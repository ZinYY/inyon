import { afterAll, expect, mock, spyOn, test } from 'bun:test'
import { api } from '../../lib/api.ts'
import { screen } from '@testing-library/react'
import { contextOf, contextDescription, quotaOf, quotaLabel, UsagePanel, UsageSummary } from './Usage.tsx'
import { chatInfo, host } from '../../test/fixtures.ts'
import { renderSettled } from '../../test/render.tsx'

afterAll(() => mock.restore())

test('context keeps zero, accepts percentage-only status and uses a newer request after compaction', () => {
  expect(contextOf({ updatedAt: 1000, contextUsed: 0, contextSize: 100000 })).toMatchObject({ used: 0, pct: 0 })
  expect(contextOf({ updatedAt: 1000, contextPct: 12, contextSize: 100000 })).toMatchObject({ pct: 12 })
  const ctx = contextOf({ updatedAt: 1000, contextUsed: 80000, contextSize: 100000, contextPct: 80 }, chatInfo({
    stats: { turns: 1, compactions: 1, contextTokens: 10000, contextAt: 5000, compactedAt: 5000 },
  }))
  expect(ctx).toMatchObject({ used: 10000, pct: 10, fromTranscript: true, compacted: true })
  expect(contextDescription(ctx)).toBe('10% used · last recorded request')
  const missing = contextOf({ updatedAt: 1000, contextUsed: 80000, contextSize: 100000, contextPct: 80 }, chatInfo({
    stats: { turns: 1, compactions: 1, contextAt: 5000, compactedAt: 5000 },
  }))
  expect(missing.used).toBeUndefined()
  expect(missing.pct).toBeUndefined()
})

test('agy quota shows remaining, and an expired report never promises a full quota', () => {
  const raw = { pct: 25, resetsAt: Date.now() / 1000 + 3600 }
  expect(quotaLabel(quotaOf(raw, 'antigravity')!)).toBe('75% remaining')
  const expired = { ...raw, resetsAt: Date.now() / 1000 - 60 }
  expect(quotaLabel(quotaOf(expired, 'antigravity')!)).toBe('Awaiting update')
  expect(quotaOf(expired, 'antigravity')!.pct).toBe(25)
  // Preserve the existing Codex/Claude display convention.
  expect(quotaLabel(quotaOf(raw, 'codex')!)).toBe('25%')
  expect(quotaOf(expired, 'claude')).toMatchObject({ pct: 0, reset: true })
})

test('an older agy session explains the missing native report while showing log token usage', async () => {
  await renderSettled(<UsagePanel agent="antigravity" host={host('box', { agyIntegration: 'installed' })}
    status={{ updatedAt: 0, model: 'Gemini Example' }} info={chatInfo({ agent: 'antigravity', stats: {
      turns: 1, compactions: 0, contextTokens: 420000, contextAt: 5000,
    } })} />)
  expect(screen.getByText('420k')).toBeTruthy()
  expect(screen.getByText('Window size not reported · last recorded request')).toBeTruthy()
  expect(screen.getByText(/Status integration is installed, but this session/)).toBeTruthy()
  expect(screen.getAllByText('Not reported yet')).toHaveLength(2)
  expect(screen.queryByText('0% used')).toBeNull()
})

test('a native agy update replaces the waiting state with context and both quotas', async () => {
  const info = chatInfo({ agent: 'antigravity' })
  const page = await renderSettled(<UsageSummary info={info} status={{ updatedAt: 0 }} integration="installed" />)
  expect(screen.getByText(/this session has not reported usage yet/)).toBeTruthy()
  page.rerender(<UsageSummary info={info} integration="installed" status={{
    updatedAt: Date.now(), contextSize: 1000000, contextUsed: 250000, contextPct: 25,
    fiveHour: { pct: 20, resetsAt: Date.now() / 1000 + 3600 },
    sevenDay: { pct: 30, resetsAt: Date.now() / 1000 + 86400 },
  }} />)
  expect(screen.getByText('250k / 1M')).toBeTruthy()
  expect(screen.getByText('25% used')).toBeTruthy()
  expect(screen.getByText('80% remaining')).toBeTruthy()
  expect(screen.getByText('70% remaining')).toBeTruthy()
  expect(screen.queryByText(/this session has not reported usage yet/)).toBeNull()
  expect(screen.getByText(/Last agy status/)).toBeTruthy()
})

test('plan limits shows an account without quota data and ignores another session', async () => {
  const lookup = spyOn(api, 'usageAccount')
  try {
    const box = host('box')
    for (const kind of ['claude', 'codex', 'antigravity'] as const) {
      const account = kind === 'claude' ? 'API based' : 'walker@example.org'
      const sessionId = kind === 'antigravity' ? 'different' : 'trip'
      lookup.mockResolvedValueOnce({ pid: 7, agent: kind, sessionId, account })
      const view = await renderSettled(<UsagePanel host={box} pane="%7" agent={kind}
        agentInfo={{ pid: 7, kind, sessionId: 'trip', state: 'idle' }} />)
      expect(await screen.findByText('Account: ' + (sessionId === 'trip' ? account : 'Unavailable'))).toBeTruthy()
      view.unmount()
    }
    expect(lookup).toHaveBeenCalledTimes(3)
  } finally {
    lookup.mockRestore()
  }
})
