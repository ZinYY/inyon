import { forkChecks, type ReplyPoint } from './ForkButton.tsx'
import { useMessageNavigation } from './MessageNavigation.tsx'
import { type RefreshOptions, changeConversation, isClearing, waitForConnection, recoverConnection } from '../../lib/clearConversation.ts'
import { readingPosition, rememberReadingPosition } from '../../lib/readingPosition.ts'
import { ClearingConversation, ConversationWait } from './ClearingConversation.tsx'
import { ConversationColumn, ComposerDock } from './ChatChrome.tsx'
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import clsx from 'clsx'
import { ArrowDown, History, Play, SquareTerminal } from 'lucide-react'
import { agentDef, chatKey, type AgentKind, type HeldPrompt, type HostStatus, type LiveItem } from '@inyon/protocol'
import { pendingTextQuestion } from '../../lib/asyncQuestion.ts'
import { lastAsk } from '../../lib/lastAsk.ts'
import { socket } from '../../lib/socket.ts'
import { msgKey, notifyTag, patchChat, PENDING_MS, toast, useStore, type PendingMessage } from '../../lib/store.ts'
import { clearNativeNotification } from '../../lib/native.ts'
import { accepted, othersSends, settle as settleSends } from '../../lib/pending.ts'
import { buildRows, type UserItem } from '../../lib/chat.ts'
import { api, isTransient, withRetries } from '../../lib/api.ts'
import { AgentLogo, useReplyFont } from '../../lib/skin.tsx'
import { Button, Empty, openMenu } from '../ui/primitives.tsx'
import { AssistantTurn, ChatAgent, ChatFork, ChatRewind, CommandRow, GoalRow, LiveTurn, NoticeRow, PendingBubble, QueuedBubble, UserMessage, WorkingIndicator } from './Messages.tsx'
import { ChatHost } from './agent.ts'
import { ReplyFont } from './copy.tsx'
import { PromptCard } from './PromptCard.tsx'
import { ChatJobs } from './Tools.tsx'
import { Composer, restoreRewindDraft, seedForkDraft } from './Composer.tsx'
import { FailedScreen } from './FailedScreen.tsx'
import { HeldBubble } from './HeldBubble.tsx'
import { ScheduledBubble } from './ScheduledBubble.tsx'
import { sendsFor } from '../../lib/organize.ts'
import { backgroundText, failureText } from '../ui/status.tsx'
import { confirmAction } from '../Confirm.tsx'
import { HelpLink } from '../ConnectSheet.tsx'
import { isPhone } from '../../lib/phone.ts'

const NO_AGENTS: AgentKind[] = []
const NO_QUEUE: string[] = []
const NO_HELD: HeldPrompt[] = []
const NO_PENDING: PendingMessage[] = []
const NO_LIVE: LiveItem[] = []

export function ChatView({ host, pane, agent, onTerminal, onFork, controls, ultracode }: { host: string; pane: string; agent?: AgentKind; onTerminal: () => void; onFork?: (pane: string) => void; controls?: React.ReactNode; ultracode?: boolean }) {
  const key = chatKey(host, pane)
  const currentChat = useStore((s) => s.chats[key])
  const operation = currentChat?.clearing
  const chat = operation?.retained ?? currentChat
  const clearing = !!operation
  const hubUp = useStore((s) => s.connected)
  const machine = useStore((s) => s.hosts.find((h) => h.config.id === host))
  const hostsStale = useStore((s) => s.hostsStale)
  const machineDown = !!machine && machine.status !== 'online'
  const connected = hubUp && !machineDown
  useLayoutEffect(() => {
    if (!connected && currentChat?.loaded) waitForConnection(host, pane)
  }, [host, pane, connected, currentChat?.loaded])
  useEffect(() => {
    if (!connected || !operation?.reconnect) return
    if (operation.phase !== 'failed') { void recoverConnection(host, pane); return }
    const timer = setTimeout(() => void recoverConnection(host, pane), 5000)
    return () => clearTimeout(timer)
  }, [host, pane, connected, operation?.id, operation?.phase])
  const installed = useStore((s) => s.hosts.find((h) => h.config.id === host)?.agents) ?? NO_AGENTS
  // why the last turn stopped, when it ended on an error (a rate limit, signed out)
  const failure = useStore((s) => {
    const f = s.hosts.find((h) => h.config.id === host)?.sessions.flatMap((x) => x.windows).flatMap((w) => w.panes).find((p) => p.id === pane)?.agent?.failure
    return f && failureText(f)
  })
  const scroller = useRef<HTMLDivElement>(null)
  const list = useRef<HTMLDivElement>(null)
  const [screenOpen, setScreenOpen] = useState(false)
  // follow new output only while the reader is at the bottom; any move up turns it off
  const stick = useRef(true)
  // the first rows on screen and where they were, so content changing above them doesn't move what's
  // read (several: the top one is rebuilt when older messages join its turn)
  const anchor = useRef<{ id: string; top: number }[]>([])
  const lastTop = useRef(0)
  const touchY = useRef<number | null>(null)
  // when the reader last touched, wheeled or keyed: only then is a move up theirs (content shrinking
  // below also moves the scroll position up, and that mustn't stop following)
  const inputAt = useRef(0)
  const [atBottom, setAtBottom] = useState(true)
  const loadingMore = !!currentChat?.readingMore
  const setLoadingMore = (value: boolean) => patchChat(key, () => ({ readingMore: value || undefined }))
  const positioned = useRef(false)
  const font = useReplyFont(agent)

  useEffect(() => socket.subscribeChat(host, pane), [host, pane])

  const rows = useMemo(() => buildRows(chat?.items ?? []), [chat?.items])
  const screen = chat?.screen
  const chatCapable = agent ? agentDef(agent).chat : true
  // a terminal-first agent's chat info says nothing until the hub looks: its pane says whether it runs
  const livePane = machine?.sessions.flatMap((s) => s.windows).flatMap((w) => w.panes).find((p) => p.id === pane)
  // A bookmarked pane can be gone even though its last local snapshot is
  // readable. No watcher can answer chat.more until that pane exists again.
  const moreAvailable = !!chat?.hasMore && !!chat.items.length && !(currentChat?.stale && !livePane)
  const paneAgent = livePane?.agent
  const shell = connected && !hostsStale && machine?.status === 'online' && !!livePane && !paneAgent
  const identifying = connected && !!paneAgent && (paneAgent.kind === 'codex' || paneAgent.kind === 'claude') && !paneAgent.sessionId
  const switching = connected && !!paneAgent?.sessionId && (paneAgent.kind === 'codex' || paneAgent.kind === 'claude') && !!chat?.loaded && chat.info?.sessionId !== paneAgent.sessionId
  useEffect(() => {
    if (!switching || clearing) return
    // Overview and chat arrive separately. If a switch's reset was missed, ask for the current
    // snapshot instead of leaving this pane disabled until a manual reload or reconnect.
    let delay = 3000
    const refresh = () => {
      socket.refreshChat(host, pane)
      delay = Math.min(delay * 2, 15000)
      timer = setTimeout(refresh, delay)
    }
    let timer = setTimeout(refresh, delay)
    return () => clearTimeout(timer)
  }, [host, pane, switching, clearing, paneAgent?.sessionId])
  const running = !shell && (chatCapable ? (chat?.info?.running ?? true) : !machine || !!paneAgent)
  const sideConversation = (chat?.info?.codexSide || chat?.info?.transcriptPath?.startsWith('codex-side:')) === true
  const working = !!screen?.working
  const prompt = screen?.prompt
  // a question asked before the connection dropped (opened from its alert, say) keeps its buttons,
  // held until the machine is back and its own screen takes over
  const shownPrompt = prompt ?? (connected ? undefined : lastAsk(host, pane))
  const textQuestion = useMemo(() => agent === 'codex' ? pendingTextQuestion(chat?.items ?? []) : undefined, [agent, chat?.items])
  const reconnecting = useReconnecting(machine?.status)
  const waiting = clearing || !connected || identifying || switching || !shell && (!chat?.loaded || currentChat?.catchingUp !== undefined || loadingMore)
  const waitingLabel = !hubUp ? 'Reconnecting…' : machineDown ? reconnecting ? `Reconnecting to ${machine!.config.name}…` : `${machine!.config.name} is offline`
    : identifying ? 'Waiting to identify this conversation' : switching ? 'Switching conversation…'
    : loadingMore ? 'Loading earlier messages' : currentChat?.catchingUp !== undefined ? `Loading the conversation · ${Math.round(currentChat.catchingUp * 100)}%` : 'Loading the conversation'
  const queue = chat?.info?.queue ?? NO_QUEUE
  const held = chat?.info?.held ?? NO_HELD
  const organize = useStore((s) => s.organize)
  const scheduled = useMemo(() => sendsFor(organize, host, pane), [organize, host, pane])
  // where the chat has no list to put them in (nothing running, or a terminal-first agent), the
  // messages waiting to go still show, with their Send now and Cancel
  const scheduledList = scheduled.length > 0 && (
    <div inert={waiting} className="mt-6 space-y-5">
      {scheduled.map((s) => (
        <ScheduledBubble key={s.id} host={host} pane={pane} s={s} />
      ))}
    </div>
  )
  const queued = useMemo(() => new Set(queue.map(msgKey)), [queue])
  // what the agent is writing right now, and the running command's output for the working line
  const live = chat?.live ?? NO_LIVE
  const liveOutput = working ? live.findLast((l) => l.kind === 'output')?.text : undefined
  const liveShown = live.some((l) => l.kind !== 'output' && l.text.trim())
  const compact = useStore((st) => st.settings.toolDetail) === 'compact'
  const lastRow = rows.at(-1)
  const mergedLiveRow = compact && liveShown && lastRow?.type === 'assistant' && lastRow.open ? lastRow.key : undefined
  // when the turn started: the agent's own record first, else read off its screen
  const since = working ? (chat?.info?.turn?.startedAt ?? screen?.since) : undefined
  // the hub follows every send into the agent's record (info.sends); a bubble lasts until it's there.
  // One waiting in the agent's queue shows once, as a queued bubble, until the agent takes it.
  const stored = chat?.pending ?? NO_PENDING
  const sends = chat?.info?.sends
  const unconfirmed = useMemo(() => (stored.length ? settleSends(stored, chat?.items ?? [], sends) : NO_PENDING), [stored, chat?.items, sends])
  const pending = useMemo(
    () => [...unconfirmed.filter((p) => !p.queued && !queued.has(msgKey(p.text))), ...othersSends(sends, stored).filter((p) => !queued.has(msgKey(p.text)))],
    [unconfirmed, queued, sends, stored],
  )
  useEffect(() => {
    if (JSON.stringify(unconfirmed) !== JSON.stringify(stored)) patchChat(key, (c) => ({ pending: settleSends(c.pending, c.items, c.info?.sends) }))
  }, [key, stored, unconfirmed])
  const tasks = chat?.info?.tasks
  const subagents = chat?.info?.subagents
  const jobs = useMemo(
    () => ({ tasks: new Map((tasks ?? []).map((t) => [t.id, t])), subagents: new Map((subagents ?? []).map((a) => [a.toolUseId, a])) }),
    [tasks, subagents],
  )

  const saveAnchor = () => {
    const el = scroller.current
    if (!el || !list.current) return
    const top = el.getBoundingClientRect().top
    const rows = list.current.querySelectorAll<HTMLElement>('[data-chat-anchor]')
    // Anchors are ordered and non-overlapping. Avoid measuring every old message
    // on each scroll event in a long conversation.
    let first = 0, end = rows.length
    while (first < end) {
      const middle = (first + end) >>> 1
      if (rows[middle].getBoundingClientRect().bottom > top) end = middle
      else first = middle + 1
    }
    anchor.current = Array.from({ length: Math.min(3, rows.length - first) }, (_, i) => rows[first + i])
      .map((row) => ({ id: row.dataset.chatAnchor!, top: row.getBoundingClientRect().top - top }))
    rememberReadingPosition(key, { anchors: anchor.current, top: el.scrollTop, follow: stick.current })
  }

  // the latest loadMore, for the scroll handler (which is made once)
  const more = useRef<() => void>(() => {})

  const onScroll = useCallback(() => {
    const el = scroller.current
    if (!el) return
    const away = el.scrollHeight - el.scrollTop - el.clientHeight
    if (away < 24 && !waiting && !navigation.active.current && !navigation.padded.current) stick.current = true
    else if (el.scrollTop < lastTop.current - 2 && Date.now() - inputAt.current < 1200) stick.current = false
    // scrolling up towards the top fetches earlier messages before the reader gets there
    if (!navigation.active.current && !stick.current && el.scrollTop < lastTop.current && el.scrollTop < Math.max(400, el.clientHeight)) more.current()
    lastTop.current = el.scrollTop
    setAtBottom(!navigation.padded.current && away < (navigation.active.current ? 2 : 80))
    saveAnchor()
  }, [waiting])

  const toBottom = (smooth = false) => {
    const el = scroller.current
    if (!el) return
    navigation.resetTail()
    el.scrollTo({ top: el.scrollHeight, behavior: smooth ? 'smooth' : 'auto' })
    lastTop.current = el.scrollTop
  }

  /** After content changes: follow the bottom, or keep the row being read exactly where it was. */
  const settle = () => {
    const el = scroller.current
    if (!el) return
    if (stick.current) return toBottom()
    if (navigation.target.current) return
    const parts = new Map([...list.current?.querySelectorAll<HTMLElement>('[data-chat-anchor]') ?? []].map((part) => [part.dataset.chatAnchor, part]))
    const a = anchor.current.find((x) => parts.has(x.id))
    if (a) {
      const delta = parts.get(a.id)!.getBoundingClientRect().top - el.getBoundingClientRect().top - a.top
      if (Math.abs(delta) >= 1) el.scrollTop += delta
    } else el.scrollTop = Math.max(0, Math.min(lastTop.current, el.scrollHeight - el.clientHeight))
    lastTop.current = el.scrollTop
    setAtBottom(!navigation.padded.current && el.scrollHeight - el.scrollTop - el.clientHeight < 80)
    saveAnchor()
  }

  // sending a message yourself always goes to the bottom and follows again, wherever you were
  const sentIds = useRef<Set<string> | null>(null)
  useLayoutEffect(() => {
    const ids = new Set(stored.map((p) => p.id))
    const fresh = sentIds.current && [...ids].some((id) => !sentIds.current!.has(id))
    sentIds.current = ids
    if (fresh) { navigation.cancel(); stick.current = true }
  }, [stored])

  useLayoutEffect(() => {
    if (!chat?.loaded || positioned.current) return
    positioned.current = true
    const saved = readingPosition(key)
    if (saved) { stick.current = saved.follow; anchor.current = saved.anchors; lastTop.current = saved.top; settle() }
    else { stick.current = true; toBottom() }
  }, [key, chat?.loaded])
  useLayoutEffect(() => {
    if (!waiting || !chat?.loaded) return
    // Keep the currently visible messages even if new output arrived while disconnected.
    stick.current = false
    saveAnchor()
  }, [waiting])
  useLayoutEffect(settle, [rows, working, prompt, pending.length, queue.length, stored, live, waiting])

  // older messages arrived (they're prepended; settle() kept the reading position)
  const firstSeq = chat?.items[0]?.seq
  useEffect(() => setLoadingMore(false), [firstSeq, chat?.moreAt])
  // a reply lost with the connection shouldn't leave the top spinning
  useEffect(() => {
    if (!loadingMore) return
    const t = setTimeout(() => setLoadingMore(false), 30_000)
    return () => clearTimeout(t)
  }, [loadingMore])

  // Returning from another tab acknowledges notifications without moving the reading position.
  useEffect(() => {
    if (!document.hidden) clearNativeNotification(notifyTag(host, pane))
    const onVisible = () => {
      if (document.hidden) return
      clearNativeNotification(notifyTag(host, pane))
    }
    document.addEventListener('visibilitychange', onVisible)
    return () => document.removeEventListener('visibilitychange', onVisible)
  }, [host, pane])

  // images, highlighted code and opened tool rows change heights after render
  useEffect(() => {
    const el = scroller.current
    if (!el) return
    const ro = new ResizeObserver(() => settle())
    ro.observe(el)
    if (list.current) ro.observe(list.current)
    // a finger or wheel moving the conversation down (reading back) stops following at once,
    // before the first scroll event, so streaming output can't pull the reader back
    const wheel = (e: WheelEvent) => {
      inputAt.current = Date.now()
      if (e.deltaY < 0) stick.current = false
    }
    const start = (e: TouchEvent) => {
      inputAt.current = Date.now()
      touchY.current = e.touches[0]?.clientY ?? null
    }
    const move = (e: TouchEvent) => {
      inputAt.current = Date.now()
      const y = e.touches[0]?.clientY
      if (touchY.current !== null && y !== undefined && y > touchY.current + 4) stick.current = false
    }
    // keys (PageUp, arrows) and dragging the scrollbar
    const other = () => void (inputAt.current = Date.now())
    el.addEventListener('wheel', wheel, { passive: true })
    el.addEventListener('touchstart', start, { passive: true })
    el.addEventListener('touchmove', move, { passive: true })
    el.addEventListener('keydown', other)
    el.addEventListener('pointerdown', other)
    return () => {
      ro.disconnect()
      el.removeEventListener('wheel', wheel)
      el.removeEventListener('touchstart', start)
      el.removeEventListener('touchmove', move)
      el.removeEventListener('keydown', other)
      el.removeEventListener('pointerdown', other)
    }
  }, [chat?.loaded])

  // a sent message the agent hasn't written yet: keep the bubble, but say so after a while
  useEffect(() => {
    if (!pending.some((p) => p.status === 'sent' && !p.remote)) return
    const t = setInterval(() => patchChat(key, (c) => ({ pending: c.pending.map((p) => p.status === 'sent' && !p.queued && Date.now() - p.at >= PENDING_MS
      ? { ...p, status: 'failed', error: "Still not in the conversation after 10 minutes. Check the terminal before retrying." }
      : p) })), 5000)
    return () => clearInterval(t)
  }, [key, pending])

  const loadMore = () => {
    const first = chat?.items[0]
    if (!first || loadingMore || !moreAvailable || clearing || !connected) return
    stick.current = false
    saveAnchor()
    setLoadingMore(true)
    socket.send({ t: 'chat.more', host, pane, before: first.seq })
  }
  more.current = loadMore
  const navigation = useMessageNavigation({
    scroll: scroller, list, follow: stick, session: JSON.stringify([key, chat?.info?.sessionId]),
    enabled: chatCapable && !!chat?.loaded && !clearing && connected && !switching && !identifying,
    content: rows, latest: () => { stick.current = true; toBottom(); setAtBottom(true) },
    loading: loadingMore, first: firstSeq, hasMore: moreAvailable, loadMore, saveAnchor,
  })

  /** `auto`: the resend when the connection is back, which is a retry already: one go, and if it fails too the message waits for a tap */
  const retry = async (id: string, text: string, auto = false) => {
    if (isClearing(host, pane)) return
    patchChat(key, (c) => ({ pending: c.pending.map((p) => (p.id === id ? { ...p, status: 'sending', at: Date.now(), retryable: false } : p)) }))
    try {
      await (auto ? api.send(host, pane, text, id) : withRetries(() => api.send(host, pane, text, id)))
      patchChat(key, (c) => ({ pending: accepted(c.pending, id) }))
    } catch (e) {
      patchChat(key, (c) => ({ pending: c.pending.map((p) => (p.id === id ? { ...p, status: 'failed', error: (e as Error).message, retryable: !auto && isTransient(e) } : p)) }))
    }
  }

  // messages that failed only because the connection dropped go out by themselves once it's back,
  // once: a failure that only looks like a dropped connection would otherwise resend on every reconnect
  useEffect(() => {
    if (!connected || clearing) return
    for (const p of useStore.getState().chats[key]?.pending ?? []) if (p.status === 'failed' && p.retryable && !p.remote) void retry(p.id, p.text, true)
  }, [connected, key, clearing])

  const visible = useRef(false)
  useEffect(() => {
    visible.current = true
    return () => { visible.current = false }
  }, [key])
  const source = chat?.info?.sessionId
  const fork = useCallback(async (item: UserItem | ReplyPoint, edit?: string) => {
    if (!source || !agent || !onFork || !visible.current || isClearing(host, pane)) return
    const after = !('kind' in item)
    if (edit !== undefined && (after || !edit.trim())) return
    // Inline Submit is itself explicit confirmation to fork and send.
    const confirmed = edit !== undefined || await confirmAction({
      title: after ? 'Fork after this reply?' : 'Fork before this message?',
      body: after
        ? 'The new session will include this reply. If there is a next message, it will be an unsent draft.'
        : 'The new session will start just before this message, with the message ready to edit.',
      yes: 'Fork',
    })
    if (!confirmed || !visible.current || isClearing(host, pane)) return
    // Re-read at confirmation: another client can append, rewind or switch
    // while the dialog is open. Match the saved identity, never the text.
    const current = useStore.getState().chats[key]
    if (current?.info?.sessionId !== source) {
      toast({ title: 'The conversation changed. Select the message again.', tone: 'error' })
      return
    }
    const index = current.items.findIndex(i => i.kind === (after ? 'assistant' : 'user') && i.uuid === item.uuid && i.ts === item.ts)
    if (index < 0) {
      toast({ title: 'The selected message changed. Please select it again.', tone: 'error' })
      return
    }
    const next = current.items.find((i, at): i is UserItem => at >= index && i.kind === 'user' && !i.shell)
    const draft = next?.text ?? ''
    const options: RefreshOptions = { agent, allowPrompt: true, freshFork: true, ...(edit !== undefined && { allowWorking: true }) }
    let sendError: string | undefined
    return changeConversation(host, pane, edit === undefined ? 'Forking conversation' : 'Forking and sending edited message', async () => {
      const target = await api.forkBefore(host, pane, { agent, sessionId: source, message: item.uuid, ts: item.ts,
        ...(after && { afterReply: true }), ...(edit !== undefined && { edit }) })
      if (!target.pane || target.pane === pane || target.sessionId === source) throw new Error('Could not verify the new session.')
      sendError = target.sendError
      if (target.sessionId) options.session = target.sessionId
      return target
    }, options, {
      messageFork: true,
      onReady: (target) => {
        if (edit === undefined || sendError) seedForkDraft(chatKey(host, target), edit ?? draft)
        if (sendError) toast({ title: 'Fork created. Check delivery before resending.', body: sendError, tone: 'error' })
        if (visible.current) onFork(target)
      },
    })
  }, [host, pane, agent, source, onFork, key])

  const supportsFork = !!onFork && (agent === 'codex' || agent === 'claude' || agent === 'antigravity')
  const buttonActions = useMemo(() => {
    if (!source || !agent || !supportsFork || !running || sideConversation) return
    return { observe: forkChecks(host, pane, agent, source), run: fork }
  }, [host, pane, agent, source, supportsFork, running, sideConversation, fork])

  const forkActions = useMemo(() => {
    if (!buttonActions || !source || !agent || waiting) return
    return {
      run: fork,
      check: (item: UserItem) => api.checkFork(host, pane, { agent, sessionId: source, message: item.uuid, ts: item.ts }),
    }
  }, [buttonActions, source, waiting, agent, fork, host, pane])

  const rewind = useCallback(async (item: UserItem) => {
    if (!agent || !source || !visible.current || isClearing(host, pane)) return
    const tail = useStore.getState().chats[key]?.items.findLast((i) => i.kind === 'user' && !i.shell)
    if (!tail) return
    const confirmed = await confirmAction({
      title: 'Rewind to here?',
      body: 'This message and everything after it will be removed from this conversation. Its full text will replace your draft without sending it. Files will stay unchanged.',
      yes: 'Rewind', danger: true,
    })
    if (!confirmed || !visible.current || isClearing(host, pane)) return
    const current = useStore.getState().chats[key]
    if (current?.info?.sessionId !== source || current.screen?.working || current.screen?.prompt || current.screen?.dialog ||
        !current.items.some(i => i.kind === 'user' && i.uuid === item.uuid && i.ts === item.ts && i.text === item.text)) {
      toast({ title: 'The conversation changed. Please select the message again.', tone: 'error' })
      return
    }
    let restored = false
    await changeConversation(host, pane, 'Rewinding conversation', async () => {
      const result = await api.rewind(host, pane, { agent, sessionId: source, message: item.uuid, ts: item.ts, tail: [tail.uuid, tail.ts] })
      restored = true
      return result
    }, { agent, session: source, rewound: true }, {
      onReady: () => {
        if (!restored) return
        restoreRewindDraft(key, item.text)
        toast({ title: 'Conversation rewound', tone: 'success' })
      },
    })
  }, [host, pane, agent, source, key])

  const lastOpen = (() => {
    const last = rows[rows.length - 1]
    return last?.type === 'assistant' && last.open
  })()

  // which rows come in rising: the ones added after the conversation was on screen. The first
  // batch is drawn still, so are earlier messages joining at the top, and a message that was a
  // bubble a moment ago (sent from here, or queued) takes the bubble's place without moving.
  // Each row's answer is kept, so a render while it rises can't take the class off it
  const arrivals = useRef<Map<string, boolean>>(new Map())
  const lastSeq = useRef<number | undefined>(undefined)
  const bubbles = useRef<Set<string>>(new Set())
  const waited = useRef(false)
  if (waiting) waited.current = true
  const arriving = useMemo(() => {
    const now = new Map<string, boolean>()
    if (!chat?.loaded) return now
    const seq = (k: string) => Number(k.slice(1))
    const settled = lastSeq.current !== undefined
    const replace = waited.current && !waiting
    const decide = (k: string, fresh: boolean) => now.set(k, replace ? false : arrivals.current.get(k) ?? (settled && fresh))
    for (const r of rows) decide(r.key, seq(r.key) > (lastSeq.current ?? Infinity) && !(r.type === 'user' && bubbles.current.has(r.item.text)))
    for (const p of pending) decide(`p${p.id}`, true)
    for (const q of queue) decide(`q${q}`, true)
    lastSeq.current = Math.max(lastSeq.current ?? 0, ...rows.map((r) => seq(r.key)))
    bubbles.current = new Set([...pending.map((p) => p.text), ...queue])
    arrivals.current = now
    if (!waiting) waited.current = false
    return now
  }, [rows, pending, queue, chat?.loaded, waiting])
  const rowView = (r: (typeof rows)[number]) => {
    switch (r.type) {
      case 'user':
        return <UserMessage row={r} showFork={supportsFork} buttonActions={waiting ? undefined : buttonActions} />
      case 'assistant':
        return <AssistantTurn row={r} live={working} showFork={supportsFork} buttonActions={waiting ? undefined : buttonActions}
          anchorParts liveItems={r.key === mergedLiveRow ? live : undefined} />
      case 'command':
        return <CommandRow row={r} />
      case 'goal':
        return <GoalRow row={r} />
      case 'notice':
        return <NoticeRow row={r} />
    }
  }

  return (
    <ChatAgent.Provider value={agent}>
    <ChatHost.Provider value={host}>
    <ChatFork.Provider value={forkActions}>
    <ChatRewind.Provider value={buttonActions && !working && !waiting && !prompt && !screen?.dialog && !textQuestion ? rewind : undefined}>
    <ChatJobs.Provider value={jobs}>
      <ReplyFont.Provider value={font}>
        <div className="flex min-h-0 flex-1 flex-col">
          <div data-chat-scroll ref={scroller} onScroll={onScroll} className="relative min-h-0 flex-1 overflow-y-auto overscroll-contain [overflow-anchor:none]">
            <ConversationColumn>
              {/* a terminal-first agent has no chat for the hub to load, so nothing waits on one */}
              {!chatCapable && !running ? (
                <>
                  <NotRunning host={host} pane={pane} agent={agent} installed={installed} onTerminal={onTerminal} />
                  {scheduledList}
                </>
              ) : !chatCapable ? (
                <>
                  <Empty icon={<AgentLogo kind={agent} size={28} />} title={`${agentDef(agent!).name} runs in the terminal`} action={<Button onClick={onTerminal}><SquareTerminal className="size-4" /> Open terminal</Button>}>
                    Inyon doesn't read {agentDef(agent!).name}'s conversation files yet, so use the terminal view. Status and notifications still work.
                  </Empty>
                  {scheduledList}
                </>
              ) : !running && !rows.length && !waiting ? (
                <>
                  <NotRunning host={host} pane={pane} agent={agent} installed={installed} sessionId={chat?.info?.sessionId} onTerminal={onTerminal} />
                  {scheduledList}
                </>
              ) : (
                <>
                  {sideConversation && <div className="mb-5 flex items-center justify-between gap-3 rounded-2xl border border-line bg-elev px-4 py-3">
                    <div><p className="text-sm font-medium">Side conversation</p><p className="text-xs text-fg-3">Temporary messages captured while connected.</p></div>
                    <Button size="sm" variant="ghost" disabled={clearing || !connected} onClick={() => void changeConversation(host, pane, 'Returning to main conversation', () => api.closeSide(host, pane, chat.info!.sessionId!), { agent: 'codex', differentFrom: chat.info?.sessionId, allowWorking: true })}>Close side conversation</Button>
                  </div>}
                  {moreAvailable && (
                    <div className="mb-4 min-h-8">
                        <div className="flex justify-center">
                          <Button size="sm" variant="ghost" onClick={loadMore} disabled={waiting}>
                            <History className="size-4" /> Earlier messages
                          </Button>
                        </div>
                    </div>
                  )}
                  {!rows.length && !pending.length && !waiting && (
                    <Empty icon={<AgentLogo kind={agent} size={28} />} title="New conversation">
                      Messages you send here are typed into the terminal, exactly as if you typed them there.
                    </Empty>
                  )}
                  <div ref={list} className="space-y-5">
                    {rows.map((r) => (
                      <div key={r.key} data-user-message={r.type === 'user' && !r.item.shell ? r.item.uuid : undefined} data-chat-anchor={r.type === 'assistant' ? undefined : r.type === 'user' ? r.item.uuid : r.key} className={arriving.get(r.key) && !waiting ? 'animate-slide-up' : undefined}>{rowView(r)}</div>
                    ))}
                    {pending.map((p) => (
                      <div key={p.id} inert={waiting} className={arriving.get(`p${p.id}`) ? 'animate-slide-up' : undefined}>
                        <PendingBubble p={p} onRetry={() => retry(p.id, p.text)} onDismiss={() => patchChat(key, (c) => ({ pending: c.pending.filter((x) => x.id !== p.id) }))} onScreen={() => setScreenOpen(true)} />
                      </div>
                    ))}
                    {queue.map((q, i) => (
                      <div key={`${i}:${q}`} className={arriving.get(`q${q}`) ? 'animate-slide-up' : undefined}>
                        <QueuedBubble text={q} agent={agent} />
                      </div>
                    ))}
                    {held.map((p, i) => (
                      <div key={p.id} inert={waiting} className="animate-slide-up">
                        <HeldBubble host={host} pane={pane} p={p} index={i} count={held.length} agentName={agent ? agentDef(agent).name : 'the agent'} />
                      </div>
                    ))}
                    {scheduled.map((s) => (
                      <div key={s.id} inert={waiting} className="animate-slide-up">
                        <ScheduledBubble host={host} pane={pane} s={s} />
                      </div>
                    ))}
                    {liveShown && !mergedLiveRow && <LiveTurn items={live} />}
                    {working && !prompt && !waiting && (
                      <div className={lastOpen || liveShown ? '-mt-3' : ''}>
                        <WorkingIndicator activity={screen?.activity} since={since} output={liveOutput} />
                      </div>
                    )}
                    {!working && !prompt && screen?.background && (
                      <div className="animate-fade-in flex items-center gap-3 py-1 text-[13px] text-fg-3">
                        <div className="flex size-6 shrink-0 items-center justify-center">
                          <span className="size-1.5 rounded-full bg-fg-3 pulse-soft" />
                        </div>
                        {backgroundText(screen.background)}
                      </div>
                    )}
                    {!working && !prompt && !screen?.background && failure && (
                      <div role="status" className="animate-fade-in flex items-center gap-3 py-1 text-[13px] text-fg-2">
                        <div className="flex size-6 shrink-0 items-center justify-center">
                          <span className="size-1.5 rounded-full bg-danger" />
                        </div>
                        {failure}
                      </div>
                    )}
                  </div>
                  {!running && (
                    <div className="mt-8">
                      <NotRunning host={host} pane={pane} agent={agent} installed={installed} sessionId={chat?.info?.sessionId} onTerminal={onTerminal} compact />
                    </div>
                  )}
                </>
              )}
            </ConversationColumn>
          </div>

          <div className="relative flex min-h-0 flex-col">
            {navigation.button}
            {/* always there, so it can rise in from the composer and sink back out instead of appearing and vanishing */}
            <button
              type="button"
              inert={atBottom}
              aria-hidden={atBottom}
              onClick={navigation.next}
              title={navigation.nextLabel}
              // at the side, over the end of a line rather than the middle of one (on a wide
              // screen, beside the conversation)
              className={clsx(
                'absolute -top-12 right-4 z-10 flex size-9 items-center justify-center rounded-full border border-line bg-elev text-fg-2 shadow-float transition-[opacity,transform] hover:text-fg sm:right-6',
                atBottom ? 'translate-y-2 opacity-0 duration-(--dur-exit) ease-in' : 'translate-y-0 opacity-100',
              )}
              aria-label={navigation.nextLabel}
            >
              <ArrowDown className="size-4" />
            </button>
            {(running || waiting) && chatCapable && (
              <ComposerDock>
                <div className={clsx('relative flex min-h-0 flex-col', waiting && 'min-h-28')} aria-busy={waiting}>
                <div inert={waiting} className={clsx('flex min-h-0 flex-col', waiting && 'opacity-40')}>
                {shownPrompt ? <PromptCard prompt={shownPrompt} host={host} pane={pane} disabled={waiting} /> : textQuestion && chat?.info?.sessionId ?
                  <PromptCard key={`${chat.info.sessionId}:${textQuestion.call}:${textQuestion.index}`} host={host} pane={pane}
                    disabled={waiting}
                    prompt={{ body: [textQuestion.question], options: [], multi: false, input: { label: 'Your answer', multiline: true } }}
                    onInput={(text) => api.questionReply(host, pane, chat.info!.sessionId!, textQuestion.call, textQuestion.index, text)} /> : <Composer host={host} pane={pane} agent={agent} working={working} disabled={waiting} controls={controls} ultracode={ultracode} />}
                </div>
                {waiting && (operation && connected ? <ClearingConversation host={host} pane={pane} state={operation} onTerminal={onTerminal} /> :
                  <ConversationWait label={waitingLabel} detail={<>{!connected ? 'Saved messages stay available while the connection recovers.' : 'You can keep reading while the conversation refreshes.'}{!connected && (!isPhone() || hubUp) && <HelpLink id={hubUp ? host : 'self'} />}</>} />)}
                </div>
              </ComposerDock>
            )}
          </div>
        </div>
        <FailedScreen host={host} pane={pane} open={screenOpen} onClose={() => setScreenOpen(false)} />
      </ReplyFont.Provider>
    </ChatJobs.Provider>
    </ChatRewind.Provider>
    </ChatFork.Provider>
    </ChatHost.Provider>
    </ChatAgent.Provider>
  )
}

/** How long a machine that isn't answering counts as reconnecting rather than offline. */
export const reconnect = { graceMs: 15_000 }

/**
 * True for a while after the chat opens, the app comes back to the front, or the machine drops:
 * the link is most likely coming back by itself (an app opened from an alert reconnects in a
 * few seconds), so the chat says it's reconnecting before it calls the machine offline.
 */
function useReconnecting(status: HostStatus | undefined) {
  const [fresh, setFresh] = useState(true)
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined)
  const restart = useCallback(() => {
    clearTimeout(timer.current)
    setFresh(true)
    timer.current = setTimeout(() => setFresh(false), reconnect.graceMs)
  }, [])
  useEffect(() => {
    restart()
    const onVisible = () => !document.hidden && restart()
    document.addEventListener('visibilitychange', onVisible)
    return () => {
      clearTimeout(timer.current)
      document.removeEventListener('visibilitychange', onVisible)
    }
  }, [restart])
  const was = useRef(status)
  useEffect(() => {
    if (was.current === 'online' && status !== 'online') restart()
    was.current = status
  }, [status, restart])
  return fresh
}

function NotRunning({
  host,
  pane,
  agent,
  installed,
  sessionId,
  onTerminal,
  compact,
}: {
  host: string
  pane: string
  agent?: AgentKind
  installed: AgentKind[]
  sessionId?: string
  onTerminal: () => void
  compact?: boolean
}) {
  const [busy, setBusy] = useState<string | null>(null)
  const kinds = (installed.length ? installed : (['claude'] as AgentKind[])).filter((k, i, a) => a.indexOf(k) === i)
  const start = async (kind: AgentKind, resume?: string) => {
    setBusy(resume ? 'resume' : kind)
    try {
      await changeConversation(host, pane, resume ? 'Resuming conversation' : 'Starting agent', () => api.start(host, pane, kind, resume), { agent: kind, session: resume, allowPrompt: true })
    } catch (e) {
      toast({ title: 'Could not start', body: (e as Error).message, tone: 'error' })
    } finally {
      setBusy(null)
    }
  }
  return (
    <div className={compact ? 'rounded-3xl border border-line bg-elev shadow-card p-5 text-center' : 'py-12 text-center'}>
      <p className="text-[15px] font-semibold">No agent is running in this pane</p>
      <p className="mx-auto mt-1 max-w-sm text-[13.5px] text-fg-2">The session ended or the pane is at a shell prompt.</p>
      <div className="mt-5 flex flex-wrap justify-center gap-2">
        {sessionId && agent && (
          <Button variant="accent" onClick={() => start(agent, sessionId)} loading={busy === 'resume'}>
            <History className="size-4" /> Resume conversation
          </Button>
        )}
        {!!agent && !!agentDef(agent).conversations?.length && (
          <Button variant="ghost" onClick={() => openMenu('conversations')}>
            <History className="size-4" /> Past Sessions / 历史对话
          </Button>
        )}
        {kinds.map((k) => (
          <Button key={k} onClick={() => start(k)} loading={busy === k}>
            <AgentLogo kind={k} size={16} /> Start {agentDef(k).name}
          </Button>
        ))}
        <Button variant="ghost" onClick={onTerminal}>
          <SquareTerminal className="size-4" /> Terminal
        </Button>
      </div>
      {!kinds.length && <Play className="hidden" />}
    </div>
  )
}
