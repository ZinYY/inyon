import { createContext, memo, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'
import clsx from 'clsx'
import {
  Clock3, GitFork,
  AlertTriangle, Check, ChevronRight, CircleAlert, CornerDownLeft, File as FileIcon, Image as ImageIcon, Info, Layers, Lightbulb,
  Code as CodeIcon, Loader2, MonitorX, RadioTower, RotateCcw, SquareTerminal, Target, CircleCheck, CircleX, X,
} from 'lucide-react'
import { agentDef, type AgentKind, type LiveItem } from '@inyon/protocol'
import type { Part, Row, UserItem } from '../../lib/chat.ts'
import { useStore, type PendingMessage } from '../../lib/store.ts'
import { clock, duration, messageTime } from '../../lib/format.ts'
import { haptic } from '../../lib/haptics.ts'
import { useBackCloses } from '../../lib/back.ts'
import { goalStatus } from '../../lib/goal.ts'
import { AgentSpinner } from '../ui/status.tsx'
import { AntigravityMark, CodexMark, TileMark } from '../ui/AgentMarks.tsx'
import { CopyButton, Markdown } from './Markdown.tsx'
import { createPortal } from 'react-dom'
import type { ForkCheck } from '../../lib/api.ts'
import type { MenuItem } from '../ui/primitives.tsx'
import { contextMenu, copyItem, ContextMenuPopup } from '../ui/ContextMenu.tsx'
import { Fold, useFold } from '../ui/Fold.tsx'
import { SpecialTool, ToolGroup, TurnSettled, useArrived } from './Tools.tsx'
import { ForkButton, type ForkButtonActions } from './ForkButton.tsx'
import { ChatAgent, ChatHost } from './agent.ts'
import { linkedPages, usePages } from '../../lib/pages.ts'
import { PageRows } from '../pages/shared.tsx'
import { AgentLogo } from '../../lib/skin.tsx'

export { ChatAgent }
/** Rewinds the conversation to just before a message, when the agent can (Codex). */
export const ChatRewind = createContext<((text: string) => void) | undefined>(undefined)

export const ChatFork = createContext<{
  check: (item: UserItem) => Promise<ForkCheck>
  run: (item: UserItem) => void
} | undefined>(undefined)

type Tap = { x: number; y: number; at: number }
const narrow = () => window.innerWidth < 640
const actionTarget = (target: EventTarget) => (target as Element).closest('button,a')

// Keep a clear gap around the second tap so its trailing click cannot hit a menu item.
function nearTap(x: number, y: number, hasFork: boolean) {
  const vv = window.visualViewport
  const minX = (vv?.offsetLeft ?? 0) + 8
  const minY = (vv?.offsetTop ?? 0) + 8
  const available = (vv?.width ?? window.innerWidth) - 16
  const width = Math.min(available, hasFork ? 236 : 96)
  const left = minX + Math.max(0, Math.min(x - minX - width / 2, available - width))
  const above = y - 56 >= minY
  return { left, width, top: above ? y - 56 : y + 12, transformOrigin: `${x - left}px ${above ? 'bottom' : 'top'}` }
}

// Native selection stays in charge of touch long presses. Only two nearby,
// short taps on the same narrow-screen bubble open its actions.
function useMessageToolbar() {
  const bubble = useRef<HTMLDivElement>(null)
  const toolbar = useRef<HTMLDivElement>(null)
  const touch = useRef(false)
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const start = useRef<Tap | null>(null)
  const last = useRef<Tap | null>(null)
  const [position, place] = useState<{ top: number; right: number } | { x: number; y: number }>()
  const cancel = () => {
    clearTimeout(timer.current)
    start.current = null
    last.current = null
  }
  const show = () => {
    const node = bubble.current
    if (!node || narrow()) return
    const rect = node.getBoundingClientRect()
    const viewport = node.closest('[data-chat-scroll]')?.getBoundingClientRect()
    place({ top: Math.max(4, (viewport?.top ?? 0) - 48, rect.top - 48), right: Math.max(8, window.innerWidth - rect.right) })
  }
  const showAt = (x: number, y: number) => {
    place({ x, y })
    haptic('select')
  }
  const hide = () => place(undefined)
  useEffect(() => cancel, [])
  const open = !!position
  useBackCloses(open, hide)
  useEffect(() => {
    if (!open) return
    const outside = (e: PointerEvent) => {
      if (!toolbar.current?.contains(e.target as Node)) hide()
    }
    const escape = (e: KeyboardEvent) => { if (e.key === 'Escape') hide() }
    document.addEventListener('pointerdown', outside, true)
    document.addEventListener('keydown', escape)
    document.addEventListener('scroll', hide, true)
    window.addEventListener('resize', hide)
    window.visualViewport?.addEventListener('resize', hide)
    return () => {
      document.removeEventListener('pointerdown', outside, true)
      document.removeEventListener('keydown', escape)
      document.removeEventListener('scroll', hide, true)
      window.removeEventListener('resize', hide)
      window.visualViewport?.removeEventListener('resize', hide)
    }
  }, [open])
  return {
    position, toolbar, hide, touch, show,
    handlers: {
      ref: bubble,
      onPointerDown(e: React.PointerEvent) {
        touch.current = e.pointerType === 'touch'
        if (!touch.current || e.isPrimary === false || actionTarget(e.target)) return cancel()
        start.current = { x: e.clientX, y: e.clientY, at: Date.now() }
        if (!narrow()) timer.current = setTimeout(show, 400)
      },
      onPointerMove(e: React.PointerEvent) {
        const p = start.current
        if (p && Math.hypot(p.x - e.clientX, p.y - e.clientY) > 8) cancel()
      },
      onPointerUp(e: React.PointerEvent) {
        const p = start.current
        const prev = last.current
        cancel()
        const at = Date.now()
        if (!p || !narrow() || at - p.at > 250 || Math.hypot(p.x - e.clientX, p.y - e.clientY) > 8) return
        if (prev && at - prev.at <= 350 && Math.hypot(prev.x - e.clientX, prev.y - e.clientY) <= 28) {
          showAt(e.clientX, e.clientY)
        } else {
          last.current = { x: e.clientX, y: e.clientY, at }
        }
      },
      onDoubleClick(e: React.MouseEvent) {
        // Touch browsers can synthesize dblclick after pointerup.
        if (!touch.current && narrow() && !actionTarget(e.target)) showAt(e.clientX, e.clientY)
      },
      onPointerCancel: cancel,
    },
  }
}

// Mount only for the open menu. A late result cannot enable a different prompt,
// even if both messages have identical text or the same step index after rewind.
function MessageActions({ item, desktop, close, tools }: {
  item: UserItem; desktop?: { x: number; y: number }; close: () => void; tools: ReturnType<typeof useMessageToolbar>
}) {
  const fork = useContext(ChatFork)
  const rewind = useContext(ChatRewind)
  const [checked, setChecked] = useState<{ owner: typeof fork; result: ForkCheck }>()
  useEffect(() => {
    if (!fork) return
    let active = true
    void fork.check(item).then(
      (result) => { if (active) setChecked({ owner: fork, result }) },
      () => { if (active) setChecked({ owner: fork, result: { canFork: false, reason: 'Check failed. Reopen to retry.' } }) },
    )
    return () => { active = false }
  }, [fork, item.uuid, item.ts])
  const result = checked && checked.owner === fork ? checked.result : undefined
  const items: MenuItem[] = [copyItem('copy', 'Copy', item.text, 'Message')]
  if (fork) items.push({
    key: 'fork', label: !result ? (desktop ? 'Checking fork…' : 'Checking…') : result.canFork ? 'Fork' : 'Cannot fork',
    hint: result?.reason, disabled: !result?.canFork,
    icon: !result ? <Loader2 className="size-4 animate-spin" /> : <GitFork className="size-4" />,
    onSelect: () => { if (result?.canFork) fork.run(item) },
  })
  if (desktop) {
    if (rewind) items.push({ key: 'rewind', label: 'Rewind to here…', icon: <RotateCcw className="size-4" />, onSelect: () => rewind(item.text) })
    return <ContextMenuPopup open={{ ...desktop, items }} onClose={close} />
  }
  const pos = tools.position
  const style = pos && 'x' in pos ? nearTap(pos.x, pos.y, !!fork) : pos
  return createPortal(
    <div role="toolbar" aria-label="Message actions" ref={tools.toolbar} style={style}
      className={clsx('fixed z-[80] flex h-11 items-center gap-0.5 rounded-2xl border border-line bg-elev px-1 shadow-lg',
        pos && 'x' in pos && (style && style.top < pos.y ? 'animate-pop-up' : 'animate-pop'))}
      onMouseDown={(e) => e.preventDefault()}>
      {items.map((action) => (
        <button key={action.key} type="button" disabled={action.disabled} title={typeof action.hint === 'string' ? action.hint : undefined}
          className={clsx('flex h-10 items-center justify-center gap-1.5 whitespace-nowrap rounded-xl px-3 text-sm font-medium text-fg enabled:active:bg-hover disabled:cursor-default disabled:opacity-50',
            (action.key === 'fork' || !fork) && 'grow')}
          onClick={() => { close(); action.onSelect() }}>{action.icon}{action.label}</button>
      ))}
    </div>, document.body,
  )
}

export const UserMessage = memo(function UserMessage({ row, showFork, buttonActions }: { row: Extract<Row, { type: 'user' }>; showFork?: boolean; buttonActions?: ForkButtonActions }) {
  const { item } = row
  const rewind = useContext(ChatRewind)
  const [desktop, setDesktop] = useState<{ x: number; y: number }>()
  const tools = useMessageToolbar()
  if (item.shell) {
    return (
      <div className="flex justify-end">
        {/* commands keep their lines, and a long path wraps instead of running out of the bubble */}
        <div {...contextMenu(() => [copyItem('copy', 'Copy command', item.text, 'Command')])} className="max-w-[88%] min-w-0 whitespace-pre-wrap rounded-3xl bg-bubble px-4 py-2.5 font-mono text-[13px] [overflow-wrap:anywhere]">
          <span className="mr-2 text-accent-text">!</span>
          {item.text}
        </div>
      </div>
    )
  }
  return (
    <div className="group flex flex-col items-end">
      <div
        {...tools.handlers}
        onContextMenu={(e) => {
          if (tools.touch.current || (e.nativeEvent as PointerEvent).pointerType === 'touch') {
            if (!actionTarget(e.target)) tools.show()
            return
          }
          if (!e.defaultPrevented && !e.shiftKey) {
            setDesktop({ x: e.clientX, y: e.clientY })
            e.preventDefault()
            e.stopPropagation()
          }
        }}
        className={clsx(
          'select-text max-sm:touch-manipulation relative min-w-0 max-w-[88%] whitespace-pre-wrap break-words rounded-3xl bg-bubble px-4 py-2.5 text-[15px] leading-[1.55] sm:max-w-[78%]',
        )}
      >
        {item.images > 0 && (
          <span className="mb-1.5 mr-1.5 inline-flex items-center gap-1 rounded-full border border-line bg-elev/70 px-2 py-0.5 text-xs text-fg-2">
            <ImageIcon className="size-3.5" />
            {item.images} image{item.images > 1 ? 's' : ''}
          </span>
        )}
        <MessageText text={item.text} />
      </div>
      {(desktop || tools.position) && (
        <MessageActions key={JSON.stringify([item.uuid, item.ts])} item={item} desktop={desktop} tools={tools}
          close={() => { setDesktop(undefined); tools.hide() }} />
      )}
      <div className="mt-1 flex min-h-6 max-w-full flex-wrap items-center justify-end gap-x-1 px-1 text-[12px] text-fg-3 opacity-0 transition-opacity group-focus-within:opacity-100 group-hover:opacity-100 max-sm:opacity-100">
        {item.queued && <span className="mr-1">Sent while the agent was working ·</span>}
        <div className="flex items-center gap-1 whitespace-nowrap">
          <span>{messageTime(item.ts)}</span>
          {showFork && <ForkButton key={JSON.stringify([item.uuid, item.ts])} point={item} actions={buttonActions} />}
          <CopyButton text={item.text} />
          {rewind && (
            <button
              type="button"
              title="Rewind to here"
              aria-label="Rewind to here"
              onClick={() => rewind(item.text)}
              className="grid size-6 place-items-center rounded-md hover:bg-elev hover:text-fg"
            >
              <RotateCcw className="size-3.5" />
            </button>
          )}
        </div>
      </div>
    </div>
  )
})

/** Bound both DOM text and line layout while folded. CSS clipping still lays out the entire
 * paste, which can make scrolling expensive even though only a few lines are visible. */
export function messagePreview(text: string): string {
  let end = Math.min(text.length, 1200)
  let lines = 1
  for (let i = 0; i < end; i++) {
    if (text[i] === '\n' && ++lines > 18) { end = i; break }
  }
  if (end < text.length && /[\uD800-\uDBFF]/.test(text[end - 1] ?? '')) end--
  return text.slice(0, end)
}

const MessageText = memo(function MessageText({ text }: { text: string }) {
  const [expanded, setExpanded] = useState(false)
  const preview = useMemo(() => messagePreview(text), [text])
  const long = preview.length < text.length
  return <>
    <span className={clsx('block [overflow-wrap:anywhere]', long && !expanded && 'max-h-72 overflow-hidden')}>
      <LinkedPaths text={expanded ? text : preview} />
      {long && !expanded && '…'}
    </span>
    {long && <button type="button" aria-expanded={expanded} onClick={() => setExpanded((v) => !v)} className="mt-2 block text-[13px] font-medium text-fg-2 hover:text-fg">
      {expanded ? 'Show less' : 'Show more'}
    </button>}
  </>
})

const IMAGE = /\.(png|jpe?g|gif|webp|heic|heif|avif|bmp|svg)$/i
/** an upload's name as the person picked it: the hub adds <time>-<id>- in front (features.ts uploadPath) */
export const uploadName = (path: string) => path.split('/').pop()!.replace(/^\d{6}-(?:[0-9a-f]{6}-)?/, '')

/** Uploaded files show as chips instead of long paths. */
function LinkedPaths({ text }: { text: string }) {
  const parts = text.split(/(@?\/[^\s]*\/\.inyon\/uploads\/[^\s]+)/g)
  return (
    <>
      {parts.map((p, i) =>
        /\.inyon\/uploads\//.test(p) ? (
          <span key={i} className="mx-0.5 inline-flex max-w-full items-center gap-1 rounded-md border border-line bg-elev/70 px-1.5 py-px align-baseline font-mono text-[12px] text-fg-2">
            {IMAGE.test(p) ? <ImageIcon className="size-3 shrink-0" /> : <FileIcon className="size-3 shrink-0" />}
            <span className="truncate">{uploadName(p)}</span>
          </span>
        ) : (
          <span key={i}>{p}</span>
        ),
      )}
    </>
  )
}

export function PendingBubble({ p, onRetry, onDismiss, onScreen }: { p: PendingMessage; onRetry: () => void; onDismiss: () => void; onScreen?: () => void }) {
  return (
    <div className="flex flex-col items-end">
      <div
        {...contextMenu(() => [
          copyItem('copy', 'Copy message', p.text, 'Message'),
          p.status === 'failed' && { key: 'retry', label: 'Retry', icon: <RotateCcw className="size-4" />, onSelect: onRetry },
          p.status === 'failed' && onScreen && { key: 'screen', label: 'What was on screen', icon: <MonitorX className="size-4" />, onSelect: onScreen },
          p.status === 'failed' && { key: 'dismiss', label: 'Dismiss', icon: <X className="size-4" />, separated: true, onSelect: onDismiss },
        ])}
        // the same box as the message it becomes, so nothing moves when the agent takes it
        className={clsx('max-w-[88%] whitespace-pre-wrap break-words rounded-3xl bg-bubble px-4 py-2.5 text-[15px] leading-[1.55] transition-opacity sm:max-w-[78%]', p.status !== 'failed' && 'opacity-70')}
      >
        <MessageText text={p.text} />
      </div>
      <div className="mt-1 flex h-6 items-center gap-1.5 px-1 text-[12px] text-fg-3">
        {p.status === 'sending' && (
          <>
            <Loader2 className="size-3 animate-spin" /> {p.remote ? 'Sending from another device' : 'Sending'}
          </>
        )}
        {p.status === 'sent' && (
          <>
            <Check className="size-3" /> {p.remote ? 'Sent from another device' : 'Sent'}
          </>
        )}
        {p.status === 'failed' && (
          <button type="button" onClick={onRetry} className="flex items-center gap-1 text-danger">
            <CircleAlert className="size-3" /> {p.error ?? 'Not sent'} · <RotateCcw className="size-3" /> Retry
          </button>
        )}
        <CopyButton text={p.text} />
        {p.status === 'failed' && (
          <button type="button" onClick={onDismiss} title="Dismiss" aria-label="Dismiss" className="flex size-6 items-center justify-center rounded-md hover:bg-hover hover:text-fg">
            <X className="size-3.5" />
          </button>
        )}
      </div>
    </div>
  )
}

/** A message sitting in the agent's queue: it becomes a normal bubble here once the agent takes it. */
export function QueuedBubble({ text, agent }: { text: string; agent?: AgentKind }) {
  return (
    <div className="flex flex-col items-end">
      <div className="max-w-[88%] whitespace-pre-wrap break-words rounded-3xl border border-dashed border-line-strong px-4 py-2.5 text-[15px] leading-[1.55] text-fg-2 sm:max-w-[78%]">
        <MessageText text={text} />
      </div>
      <div className="mt-1 flex h-6 items-center gap-1.5 px-1 text-[12px] text-fg-3">
        <Clock3 className="size-3" /> Queued · {agent ? agentDef(agent).name : 'the agent'} reads it at its next step
      </div>
    </div>
  )
}

function Thinking({ text }: { text: string }) {
  const [open, mounted, toggle] = useFold()
  const arrived = useArrived()
  return (
    <div className={clsx('my-1 -mx-2', arrived && 'animate-row-in')}>
      <button type="button" onClick={toggle} className="flex items-center gap-2.5 rounded-full px-2 py-1.5 text-[13px] text-fg-3 hover:bg-hover">
        <Lightbulb className="size-[15px]" />
        <span className="font-medium">Thinking</span>
        <ChevronRight className={clsx('size-3.5 transition-transform', open && 'rotate-90')} />
      </button>
      <Fold open={open} mounted={mounted}>
        <div className="ml-[30px] whitespace-pre-wrap border-l border-line-strong pl-3 text-[13.5px] italic leading-relaxed text-fg-2">{text}</div>
      </Fold>
    </div>
  )
}

function FoldedReply({ text }: { text: string }) {
  const [expanded, setExpanded] = useState(false)
  const preview = useMemo(() => messagePreview(text), [text])
  const long = preview.length < text.length
  return <><Markdown text={expanded ? text : preview + (long ? '\n\n…' : '')} className="my-2" />
    {long && <button type="button" aria-expanded={expanded} onClick={() => setExpanded(!expanded)} className="mt-2 block text-[13px] font-medium text-fg-2 hover:text-fg">{expanded ? 'Show less' : 'Show more'}</button>}</>
}

function PartView({ part, live, foldText }: { part: Part; live: boolean; foldText?: boolean }) {
  switch (part.type) {
    case 'text':
      return foldText ? <FoldedReply text={part.text} /> : <Markdown text={part.text} className="my-2" />
    case 'thinking':
      return <Thinking text={part.text} />
    case 'tools':
      return <ToolGroup calls={part.calls} live={live} />
    case 'special':
      return <SpecialTool call={part.call} live={live} />
    case 'notice':
      return part.item.subtype === 'task' ? <JobFinished item={part.item} /> : <div className="my-2 text-[13px] text-fg-3">Interrupted</div>
  }
}

/** Keep questions/approvals and assistant text visible. Collapse the work between them,
 * even when thinking interrupts a sequence of tools or there is just one step. */
function workPart(part: Part) {
  return part.type === 'thinking' || part.type === 'tools' ||
    (part.type === 'notice' && part.item.subtype === 'task') ||
    (part.type === 'special' && part.call.name === 'TodoWrite')
}

function WorkGroup({ parts, live, anchorParts }: { parts: Part[]; live: boolean; anchorParts?: boolean }) {
  const [open, setOpen] = useState(false)
  const calls = parts.flatMap((p) => p.type === 'tools' ? p.calls : p.type === 'special' ? [p.call] : [])
  const thinking = parts.some((p) => p.type === 'thinking')
  const running = live && calls.some((c) => !c.result)
  const failed = calls.filter((c) => c.result?.isError).length
  const Icon = live ? Loader2 : thinking ? Lightbulb : SquareTerminal
  return <div className="my-1" data-work-group data-chat-anchor={anchorParts ? parts[0].key : undefined}>
    <button type="button" aria-expanded={open} onClick={() => setOpen((v) => !v)}
      className="flex max-w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-[13px] text-fg-3 hover:bg-hover">
      <Icon className={clsx('size-3.5 shrink-0', live && 'animate-spin')} />
      <span className="min-w-0">
        {thinking && <span>{live && !running ? 'Thinking…' : 'Thinking'}</span>}
        {thinking && calls.length > 0 && ' · '}
        {calls.length > 0 && <span>{running ? 'Running' : 'Ran'} {calls.length} tool{calls.length === 1 ? '' : 's'}{running ? '…' : ''}</span>}
        {!thinking && !calls.length && 'Background activity'}
        {failed > 0 && <span className="text-danger"> · {failed} failed</span>}
      </span>
      <ChevronRight className={clsx('size-3.5 shrink-0 transition-transform', open && 'rotate-90')} />
    </button>
    {/* Unmount when collapsed: long thoughts/results should cost no hidden layout work. */}
    {open && <div className="ml-3 border-l border-line pl-4" data-work-details>
      {parts.map((p, i) => <div key={p.key} data-chat-anchor={anchorParts && i > 0 ? p.key : undefined}>
        {p.type === 'thinking'
          ? <div className="my-2 whitespace-pre-wrap text-[13.5px] italic leading-relaxed text-fg-2">{p.text}</div>
          : p.type === 'tools' ? <ToolGroup calls={p.calls} live={live} details />
            : <PartView part={p} live={live} />}
      </div>)}
    </div>}
  </div>
}

function ReplyParts({ parts, live, foldText, anchorParts }: { parts: Part[]; live: boolean; foldText?: boolean; anchorParts?: boolean }) {
  const compact = useStore((st) => st.settings.toolDetail) === 'compact'
  const groups: Part[][] = []
  for (const p of parts) {
    const last = groups.at(-1)
    if (compact && workPart(p) && last && workPart(last[0])) last.push(p)
    else groups.push([p])
  }
  return <>{groups.map((group, i) => compact && workPart(group[0])
    ? <WorkGroup key={`work:${group[0].key}`} parts={group} live={live && i === groups.length - 1} anchorParts={anchorParts} />
    : <div key={group[0].key} data-chat-anchor={anchorParts ? group[0].key : undefined}>
      <PartView part={group[0]} live={live} foldText={foldText} />
    </div>)}</>
}

function liveParts(items: LiveItem[]): Part[] {
  return items.filter((i) => i.kind !== 'output' && i.text.trim()).map((i) => ({ type: i.kind === 'thinking' ? 'thinking' : 'text', key: i.id, text: i.text }))
}

/** A background shell, monitor or subagent finishing, where it happened in the conversation. */
function JobFinished({ item }: { item: Extract<Row, { type: 'notice' }>['item'] }) {
  const failed = item.level !== 'info'
  const Icon = failed ? CircleX : CircleCheck
  const arrived = useArrived()
  return (
    <div className={clsx('my-1 flex items-center gap-2.5 px-0 py-1 text-[12.5px] text-fg-3', arrived && 'animate-row-in')}>
      <Icon className={clsx('size-4 shrink-0', failed ? 'text-danger' : 'text-fg-3')} />
      <span className="min-w-0 truncate">{item.text}</span>
      <span className="ml-auto shrink-0 tabular text-[12px]">{clock(item.ts)}</span>
    </div>
  )
}

export function AgentMark({ active }: { active?: boolean }) {
  const kind = useContext(ChatAgent)
  if (kind === 'antigravity') return <AntigravityMark active={active} className="size-[18px]" />
  if (kind === 'codex') return <CodexMark active={active} className="size-[19px]" />
  // a still frame of a text spinner reads as stray dots; these agents show their tile instead
  if (kind === 'devin') return <AgentLogo kind="devin" size={19} active={active} />
  if (kind === 'gemini' || kind === 'copilot' || kind === 'opencode') return <TileMark kind={kind} active={active} className="size-[19px] rounded-[5px]" />
  return <AgentSpinner kind={kind} active={active} className="text-[19px]" />
}

/**
 * The pages a finished reply links to (what `inyon pages add` prints), as cards that open them.
 * Only pages the list has, so a link to one that's gone or on a hub this app doesn't reach shows
 * nothing.
 */
function PageCards({ text }: { text: string }) {
  const host = useContext(ChatHost)
  const all = usePages((s) => s.pages)
  const ids = useMemo(() => (host ? linkedPages(text, host) : []), [text, host])
  const pages = useMemo(() => ids.flatMap((id) => all?.find((p) => p.id === id) ?? []).slice(0, 3), [ids, all])
  if (!pages.length) return null
  return <PageRows pages={pages} className="my-3" />
}

export const AssistantTurn = memo(function AssistantTurn({ row, live, foldText, anchorParts, liveItems, showFork, buttonActions }: { showFork?: boolean; buttonActions?: ForkButtonActions; row: Extract<Row, { type: 'assistant' }>; live: boolean; foldText?: boolean; anchorParts?: boolean; liveItems?: LiveItem[] }) {
  const text = row.parts.filter((p) => p.type === 'text').map((p) => (p as { text: string }).text).join('\n\n')
  // Native resume (notably Claude SDK forks) may omit the turn_duration
  // marker. The last saved answer still gets its footer when the CLI is idle.
  const endsInText = row.parts.at(-1)?.type === 'text'
  const footer = !row.open || (showFork && !live && !liveItems?.length && endsInText)
  const menu = contextMenu((e) => {
    const code = (e.target as Element).closest?.('pre')?.textContent
    return [code && copyItem('copy-code', 'Copy code', code, 'Code', <CodeIcon className="size-4" />), footer && !!text && copyItem('copy', 'Copy reply', text, 'Reply')]
  })
  // once this reply has been painted, the steps that join it afterwards come in rising
  const settled = useRef(false)
  useEffect(() => {
    settled.current = true
  }, [])
  const isSettled = useCallback(() => settled.current, [])
  return (
    <div className="group flex gap-3" data-live={liveItems?.length ? true : undefined}>
      <div className="mt-[2px] hidden size-6 shrink-0 items-center justify-center sm:flex">
        <AgentMark />
      </div>
      <div {...menu} className="min-w-0 flex-1">
        <TurnSettled.Provider value={isSettled}>
          <ReplyParts parts={liveItems ? [...row.parts, ...liveParts(liveItems)] : row.parts} live={live && row.open} foldText={foldText} anchorParts={anchorParts} />
        </TurnSettled.Provider>
        {!row.open && text.includes('/pages/') && <PageCards text={text} />}
        {footer && (
          <div className="mt-1 flex min-h-7 flex-wrap items-center gap-x-1 whitespace-nowrap text-[12px] text-fg-3 opacity-0 transition-opacity group-focus-within:opacity-100 group-hover:opacity-100 max-sm:opacity-100">
            {text && <CopyButton text={text} className="-ml-1.5" />}
            {text && showFork && row.reply && <ForkButton key={JSON.stringify([row.reply.uuid, row.reply.ts, row.open])} point={row.reply} actions={endsInText ? buttonActions : undefined} />}
            <span>{messageTime(row.ts)}</span>
            {row.durationMs ? <span>· worked {duration(row.durationMs)}</span> : null}
          </div>
        )}
      </div>
    </div>
  )
})

export function CommandRow({ row }: { row: Extract<Row, { type: 'command' }> }) {
  const [open, mounted, toggle] = useFold()
  const shell = row.name === '!'
  const out = row.output?.replace(/\x1b\[[0-9;]*m/g, '').trim()
  return (
    <div className="flex flex-col items-center">
      <button
        type="button"
        onClick={() => out && toggle()}
        className={clsx('inline-flex max-w-full items-center gap-2 rounded-full border border-line bg-elev px-3 py-1 text-[12.5px] text-fg-2', out && 'hover:bg-hover')}
      >
        {shell && <SquareTerminal className="size-3.5 text-fg-3" />}
        <span className="truncate font-mono text-[12px]">
          {shell ? 'shell output' : row.name ? `/${row.name.replace(/^\/+/, '')}${row.args ? ` ${row.args}` : ''}` : 'command output'}
        </span>
        {out && <ChevronRight className={clsx('size-3.5 text-fg-3 transition-transform', open && 'rotate-90')} />}
      </button>
      {out && (
        <Fold open={open} mounted={mounted} className="w-full">
          <pre className="mt-2 max-h-72 w-full overflow-auto whitespace-pre-wrap rounded-2xl border border-line bg-code px-4 py-3 font-mono text-[12px] leading-relaxed text-fg-2">{out}</pre>
        </Fold>
      )}
    </div>
  )
}

export function GoalRow({ row }: { row: Extract<Row, { type: 'goal' }> }) {
  const { item } = row
  return (
    <div className={clsx('flex items-start gap-2.5 rounded-2xl border px-4 py-3 text-[13.5px]', item.met ? 'border-line bg-sunken' : 'border-dashed border-line-strong')}>
      <Target className={clsx('mt-0.5 size-4 shrink-0', item.met ? 'text-fg' : 'text-fg-3')} />
      <div className="min-w-0">
        <div className="font-medium">{item.met ? 'Goal met' : item.cleared ? 'Goal cleared' : item.status ? `Goal: ${goalStatus(item.status)}` : 'Goal set'}</div>
        <div className="mt-0.5 line-clamp-3 text-fg-2">{item.condition}</div>
        {item.met && item.reason && <div className="mt-1 line-clamp-3 text-[12.5px] text-fg-3">{item.reason}</div>}
      </div>
    </div>
  )
}

export function NoticeRow({ row }: { row: Extract<Row, { type: 'notice' }> }) {
  const { item } = row
  if (item.subtype === 'task') return <JobFinished item={item} />
  if (item.subtype === 'compact') {
    return (
      <div className="flex items-center gap-3 py-1 text-[12px] text-fg-3">
        <div className="h-px flex-1 bg-line" />
        <Layers className="size-3.5" />
        {item.text}
        <div className="h-px flex-1 bg-line" />
      </div>
    )
  }
  if (item.subtype === 'rc') {
    return (
      <div className="flex items-center justify-center gap-2 py-0.5 text-[12px] text-fg-3">
        <RadioTower className="size-3.5" />
        Remote Control turned on
      </div>
    )
  }
  if (item.subtype === 'recap') {
    return (
      <div className="rounded-2xl border border-line bg-sunken px-4 py-3 text-[13.5px] leading-relaxed text-fg-2">
        <div className="mb-1 flex items-center gap-1.5 text-[12.5px] font-medium text-fg-3">
          <CornerDownLeft className="size-3.5" /> While you were away
        </div>
        {item.text}
      </div>
    )
  }
  const Icon = item.level === 'info' ? Info : AlertTriangle
  return (
    <div
      className={clsx(
        'flex items-start gap-2 rounded-xl px-3.5 py-2.5 text-[13.5px]',
        item.level === 'error' ? 'bg-danger-soft text-danger' : item.level === 'warn' ? 'bg-warn-soft text-warn' : 'bg-sunken text-fg-2',
      )}
    >
      <Icon className="mt-0.5 size-4 shrink-0" />
      <span className="min-w-0 break-words">{item.text}</span>
    </div>
  )
}

/** A tick every second while `on`, so an elapsed time keeps counting. */
function useTicking(on: boolean) {
  const [, setTick] = useState(0)
  useEffect(() => {
    if (!on) return
    const t = setInterval(() => setTick((n) => n + 1), 1000)
    return () => clearInterval(t)
  }, [on])
}

/**
 * `since`: when the turn started (unix ms), counted up every second. `output`: the last of what a
 * running command has printed, shown as the line's detail (Codex).
 */
export function WorkingIndicator({ activity, since, output }: { activity?: string; since?: number; output?: string }) {
  const [verb, rest] = (activity ?? 'Working…').split(/ \((.*)\)$/)
  useTicking(!!since && !rest)
  const elapsed = since ? Math.max(0, Date.now() - since) : 0
  const tail = output?.trimEnd().split('\n').pop()?.trim()
  return (
    <div className="animate-fade-in flex items-center gap-3 py-1">
      <div className="flex size-6 shrink-0 items-center justify-center">
        <AgentMark active />
      </div>
      <div className="min-w-0 truncate text-[13.5px]">
        <span className="font-medium text-accent-text">{verb}</span>
        {rest ? (
          <span className="text-fg-3"> {rest.replace(/\s*·\s*esc to interrupt/i, '')}</span>
        ) : since && elapsed >= 1000 ? (
          <span className="text-fg-3 tabular-nums"> {duration(elapsed)}</span>
        ) : null}
        {tail && <span className="ml-2 font-mono text-[12px] text-fg-3">{tail}</span>}
      </div>
    </div>
  )
}

/**
 * The reply as the agent writes it, above the working line: Codex's from its app-server, with its
 * thinking folded and a plan, and Claude Code's, Copilot's and Antigravity's as read off the screen,
 * as Markdown. It fades in once and then only grows; the finished message takes its place with the
 * same text, so nothing moves when it lands.
 */
export function LiveTurn({ items }: { items: LiveItem[] }) {
  const shown = liveParts(items)
  if (!shown.length) return null
  return (
    <div className="animate-fade-in flex gap-3" data-live>
      <div className="mt-[2px] hidden size-6 shrink-0 items-center justify-center sm:flex">
        <AgentMark />
      </div>
      <div className="min-w-0 flex-1">
        <ReplyParts parts={shown} live />
      </div>
    </div>
  )
}
