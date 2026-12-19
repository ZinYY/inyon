import { expect, test } from 'bun:test'
import { act, renderHook } from '@testing-library/react'
import { AGENTS, chatKey, type AgentStatus } from '@inyon/protocol'
import { currentModelId, openCodeStatus, useSession } from './useSession.ts'
import { patchChat, useStore } from '../../lib/store.ts'
import { agentPane, chatInfo, host } from '../../test/fixtures.ts'
import { flush } from '../../test/render.tsx'
import { api, emit } from '../../test/fakes.ts'

test('reloading chat rebuilds the reader without sending an agent command', async () => {
  const { result } = renderHook(() => useSession('box', '%1'))
  await result.current.actions.reloadChat()
  expect(api.refreshConversation).toHaveBeenCalledWith('box', '%1', expect.objectContaining({ allowStopped: true, allowWorking: true, allowPrompt: true }))
  expect(api.send).not.toHaveBeenCalled()
  expect(api.restart).not.toHaveBeenCalled()
})

test('an online shell does not inherit the agent identity from a saved chat', async () => {
  useStore.setState({ connected: true, hostsStale: false, hosts: [host('box', { panes: [agentPane('%1', 'codex', { agent: undefined })] })] })
  emit({ t: 'chat.info', key: chatKey('box', '%1'), info: chatInfo({ agent: 'codex', sessionId: 'old', running: false, title: 'Old conversation' }) })
  const { result } = renderHook(() => useSession('box', '%1'))
  await flush()
  expect(result.current.agent).toBeUndefined()
  expect(result.current.info).toBeUndefined()
  expect(result.current.locked).toBe(false)
  act(() => useStore.setState({ connected: false }))
  expect(result.current.agent).toBe('codex')
})

for (const agent of ['claude', 'codex'] as const) {
  test(`${agent} history switching keeps chat and its wait state through the temporary shell`, async () => {
    const key = chatKey('box', '%1')
    useStore.setState({ connected: true, hostsStale: false, hosts: [host('box', { panes: [agentPane('%1', agent)] })] })
    const old = chatInfo({ agent, sessionId: 'old', title: 'Walk and coffee' })
    emit({ t: 'chat.info', key, info: old })
    const { result } = renderHook(() => useSession('box', '%1'))
    await flush()
    for (const phase of ['clearing', 'refreshing', 'failed'] as const) {
      act(() => {
        const chat = useStore.getState().chats[key]!
        patchChat(key, () => ({ clearing: { phase, label: 'Switching conversation', options: { agent, session: 'other' }, retained: { ...chat, info: old } } }))
        useStore.setState({ hosts: [host('box', { panes: [agentPane('%1', agent, { agent: undefined, command: 'cmd' })] })] })
        emit({ t: 'chat.info', key, info: chatInfo({ running: false }) })
      })
      expect(result.current.agent).toBe(agent)
      expect(result.current.info?.sessionId).toBe('old')
      expect(result.current.locked).toBe(true)
    }
    act(() => {
      useStore.setState({ hosts: [host('box', { panes: [agentPane('%1', agent, { agent: { kind: agent, pid: 2, state: 'idle', sessionId: 'other' } })] })] })
      patchChat(key, () => ({ info: chatInfo({ agent, sessionId: 'other' }), clearing: undefined, loaded: true, stale: undefined, catchingUp: undefined }))
    })
    expect(result.current.agent).toBe(agent)
    expect(result.current.info?.sessionId).toBe('other')
    expect(result.current.locked).toBe(false)
  })
}

test('Claude shows confirmed controls before another turn, without carrying them across resume', async () => {
  const live: AgentStatus = { model: 'Opus 5.5', effort: 'high', updatedAt: 1000 }
  const confirmed: AgentStatus = { model: 'Sonnet 5.5', modelId: 'sonnet', effort: 'low', updatedAt: 1000 }
  useStore.setState({ hosts: [host('box', { panes: [agentPane('%1', 'claude', { agent: { kind: 'claude', pid: 1, state: 'idle', sessionId: 'one', status: live } })] })] })
  // Use the same incoming chat.info path as the WebSocket, including its conversation identity.
  emit({ t: 'chat.info', key: chatKey('box', '%1'), info: chatInfo({ sessionId: 'one', status: confirmed }) })
  const { result, unmount } = renderHook(() => useSession('box', '%1'))
  await flush()
  expect(result.current.status).toMatchObject({ model: 'Sonnet 5.5', effort: 'low' })
  act(() => emit({ t: 'chat.info', key: chatKey('box', '%1'), info: chatInfo({ sessionId: 'other', status: confirmed }) }))
  await flush()
  expect(result.current.status).toMatchObject({ model: 'Opus 5.5', effort: 'high' })
  unmount()
})

test("OpenCode's footer decides the model and variant; its record keeps the numbers; the footer's fill in", () => {
  const record: AgentStatus = { model: 'opencode/big-pickle', modelId: 'opencode/big-pickle', contextUsed: 15844, costUsd: 0.5, updatedAt: 10 }
  const live: AgentStatus = { model: 'Space Bunny Free', modelId: 'opencode/space-bunny-free', effort: 'high', contextSize: 1048576, contextPct: 2, contextUsed: 20000, costUsd: 0.9, updatedAt: 20 }
  expect(openCodeStatus(record, live)).toEqual({ model: 'Space Bunny Free', modelId: 'opencode/space-bunny-free', effort: 'high', contextSize: 1048576, contextUsed: 15844, costUsd: 0.5, updatedAt: 20 })
  // nothing read yet from the record: the sidebar's numbers stand in
  expect(openCodeStatus(undefined, live)).toMatchObject({ contextUsed: 20000, contextPct: 2, costUsd: 0.9 })
  // the footer hidden and nothing kept: the record alone
  expect(openCodeStatus(record, { updatedAt: 0 })).toMatchObject({ model: 'opencode/big-pickle', contextUsed: 15844 })
  expect(openCodeStatus(undefined, undefined)).toBeUndefined()
})

test('an exact model id wins, and a name never stands in for a longer one', () => {
  const def = { ...AGENTS.opencode, models: [
    { id: 'openai/gpt-5', label: 'OpenAI · GPT-5' },
    { id: 'openai/gpt-5.1-codex', label: 'OpenAI · GPT-5.1 Codex' },
    { id: 'openrouter/openai/gpt-5', label: 'OpenRouter · GPT-5' },
  ] }
  expect(currentModelId(def, { modelId: 'openai/gpt-5', updatedAt: 0 })).toBe('openai/gpt-5')
  expect(currentModelId(def, { modelId: 'openai/gpt-5.1-codex', updatedAt: 0 })).toBe('openai/gpt-5.1-codex')
  expect(currentModelId(def, { model: 'GPT-5.1 Codex', updatedAt: 0 })).toBe('openai/gpt-5.1-codex')
  expect(currentModelId(def, { model: 'OpenRouter · GPT-5', updatedAt: 0 })).toBe('openrouter/openai/gpt-5')
  expect(currentModelId(def, undefined, 'openai/gpt-5.1-codex')).toBe('openai/gpt-5.1-codex')
  expect(currentModelId(AGENTS.claude, { model: 'Opus 5.5', updatedAt: 0 })).toBe('opus')
})

const effortOf = async (status: Omit<AgentStatus, 'updatedAt'>) => {
  useStore.setState({ hosts: [host('box', { panes: [agentPane('%1', 'claude', { agent: { kind: 'claude', pid: 1, state: 'idle', status: { ...status, updatedAt: 1 } } })] })] })
  const { result } = renderHook(() => useSession('box', '%1'))
  await flush()
  return result.current.status?.effort
}

test("missing effort stays unknown; only an explicit default uses the model catalogue", async () => {
  expect(await effortOf({ model: 'Opus 5.5' })).toBeUndefined()
  expect(await effortOf({ model: 'Sonnet 5.5' })).toBeUndefined()
  expect(await effortOf({ model: 'Opus 5.5', effort: 'default' })).toBe('high')
  expect(await effortOf({ model: 'Sonnet 5.5', effort: 'default' })).toBe('medium')
  expect(await effortOf({ model: 'Opus 5.5', effort: 'xhigh' })).toBe('xhigh')
  expect(await effortOf({ model: 'Opus 5.5', effort: 'low' })).toBe('low')
  // a model whose default isn't known stays unknown
  expect(await effortOf({ model: 'Haiku 5.5' })).toBeUndefined()
})

test('Orchestrator catalog identity wins over the underlying model shown in its footer', () => {
  const def = { ...AGENTS.antigravity, models: [
    { id: 'gemini-4-neon', label: 'Gemini 4 Neon', efforts: ['low', 'high', 'xhigh'] },
    { id: 'gemini-pro-orchestrator-neon', label: 'Orchestrator (Neon)', efforts: [] },
  ] }
  expect(currentModelId(def, { modelId: 'Orchestrator (Neon)', model: 'Orchestrator · Gemini 4 Neon', effort: 'xhigh', updatedAt: 1 })).toBe('gemini-pro-orchestrator-neon')
  expect(currentModelId(def, { modelId: 'gemini-4-neon', model: 'Gemini 4 Neon', updatedAt: 1 })).toBe('gemini-4-neon')
})


test('Claude family aliases never relabel a different concrete version', () => {
  for (const [id, label] of [['claude-opus-4-6', 'Opus 4.6'], ['claude-opus-4-6[1m]', 'Opus 4.6'], ['claude-sonnet-4-5', 'Sonnet 4.5'], ['claude-haiku-4-5-20251001', 'Haiku 4.5']]) {
    expect(currentModelId(AGENTS.claude, { modelId: id, model: label, updatedAt: 1 })).toBeUndefined()
    expect(currentModelId(AGENTS.claude, { model: label, updatedAt: 1 })).toBeUndefined()
    expect(currentModelId(AGENTS.claude, undefined, id)).toBeUndefined()
  }
  expect(currentModelId(AGENTS.claude, { modelId: 'claude-opus-5-5', model: 'Opus 5.5', updatedAt: 1 })).toBe('opus')
  expect(currentModelId(AGENTS.claude, { modelId: 'opus', updatedAt: 1 })).toBe('opus')
  expect(currentModelId(AGENTS.claude, { modelId: 'opus', model: 'Opus 4.6', updatedAt: 1 })).toBeUndefined()
  expect(currentModelId(AGENTS.claude, { modelId: 'claude-opus-4-6', model: 'Opus 5.5', updatedAt: 1 })).toBeUndefined()
})

test('an older Claude version does not inherit current-family context or default effort', async () => {
  useStore.setState({ hosts: [host('box', { panes: [agentPane('%1', 'claude', { agent: { kind: 'claude', pid: 1, state: 'idle', status: { model: 'Opus 4.6', modelId: 'claude-opus-4-6', effort: 'default', updatedAt: 1 } } })] })] })
  const { result } = renderHook(() => useSession('box', '%1'))
  await flush()
  expect(result.current.status?.contextSize).toBeUndefined()
  expect(result.current.status?.effort).toBe('default')
})
