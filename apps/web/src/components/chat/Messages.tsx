import { createContext, memo, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'
import clsx from 'clsx'
import {
  Clock3, GitFork, Pencil, Ellipsis,
  AlertTriangle, Check, ChevronRight, CircleAlert, CornerDownLeft, File as FileIcon, Image as ImageIcon, Info, Layers, Lightbulb,
  Code as CodeIcon, Loader2, MonitorX, RadioTower, RotateCcw, SquareTerminal, Target, CircleCheck, CircleX, X,
} from 'lucide-react'
import { agentDef, type AgentKind, type LiveItem } from '@inyon/protocol'
import type { Part, Row, UserItem } from '../../lib/chat.ts'
import { useStore, type PendingMessage } from '../../lib/store.ts'
import { clock, duration, messageTime } from '../../lib/format.ts'
import { goalStatus } from '../../lib/goal.ts'
import { AgentSpinner } from '../ui/status.tsx'
import { AntigravityMark, CodexMark, TileMark } from '../ui/AgentMarks.tsx'
import { CopyButton, Markdown } from './Markdown.tsx'
import type { ForkCheck } from '../../lib/api.ts'
import { Button, Menu, type MenuItem } from '../ui/primitives.tsx'
import { contextMenu, copyItem, ContextMenuPopup } from '../ui/ContextMenu.tsx'
import { Fold, useFold } from '../ui/Fold.tsx'
import { SpecialTool, ToolGroup, TurnSettled, useArrived } from './Tools.tsx'
import { ForkButton, ActionIcon, type ForkButtonActions } from './ForkButton.tsx'
import { ChatAgent, ChatHost } from './agent.ts'
import { linkedPages, usePages } from '../../lib/pages.ts'
import { PageRows } from '../pages/shared.tsx'
import { AgentLogo } from '../../lib/skin.tsx'

export { ChatAgent }
/** Rewinds the conversation to just before a message, when the agent is idle. */
export const ChatRewind = createContext<((item: UserItem) => void) | undefined>(undefined)

export const ChatFork = createContext<{
  check: (item: UserItem) => Promise<ForkCheck>
  run: (item: UserItem) => void
} | undefined>(undefined)

function ReplyActions({ text, run, checking, recheck }: { text: string; run?: () => void; checking?: boolean; recheck?: () => void }) {
  return (
    <>
      <Menu width={200} trigger={({ open, toggle, ref }) => (
        <button ref={ref} type="button" title="More reply actions" aria-label="More reply actions" aria-haspopup="menu"
          aria-expanded={open} className="grid size-7 shrink-0 place-items-center rounded-md hover:bg-hover hover:text-fg"
          onClick={event => {
            event.stopPropagation()
            if (!open) recheck?.()
            toggle()
          }}>
          <Ellipsis className="size-4" />
        </button>
      )} items={[
        copyItem('copy', 'Copy', text, 'Reply'),
        {
          key: 'fork', label: checking ? 'Checking fork…' : run ? 'Fork' : 'Cannot fork',
          disabled: !run,
          icon: checking ? <Loader2 className="size-4 animate-spin" /> : <ActionIcon icon={GitFork} disabled={!run} />,
          onSelect: () => run?.(),
        },
      ]} />
      <CopyButton text={text} />
    </>
  )
}

// Mount only for the open menu. A late result cannot enable a different prompt,
// even if both messages have identical text or the same step index after rewind.
function MessageActions({ item, desktop, close, showFork, edit }: {
  showFork?: boolean; edit: () => void
  item: UserItem; desktop: { x: number; y: number }; close: () => void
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
  if (showFork) items.push({
    key: 'edit', label: fork && !result ? 'Checking edit…' : result?.canFork ? 'Edit' : 'Cannot edit',
    disabled: !result?.canFork,
    icon: fork && !result ? <Loader2 className="size-4 animate-spin" /> : <ActionIcon icon={Pencil} disabled={!result?.canFork} />,
    onSelect: () => { if (result?.canFork) edit() },
  })
  if (fork) items.push({
    key: 'fork', label: !result ? 'Checking fork…' : result.canFork ? 'Fork' : 'Cannot fork',
    hint: result?.reason, disabled: !result?.canFork,
    icon: !result ? <Loader2 className="size-4 animate-spin" /> : <ActionIcon icon={GitFork} disabled={!result.canFork} />,
    onSelect: () => { if (result?.canFork) fork.run(item) },
  })
  const canRewind = !!rewind && result?.canRewind === true
  const checkingRewind = !!rewind && !!fork && !result
  if (showFork) items.push({
    key: 'rewind', label: checkingRewind ? 'Checking rewind…' : canRewind ? 'Rewind' : 'Cannot rewind',
    disabled: !canRewind, hint: !rewind && result?.canRewind ? "Wait for the session to be idle" : undefined,
    icon: checkingRewind ? <Loader2 className="size-4 animate-spin" /> : <ActionIcon icon={RotateCcw} disabled={!canRewind} />,
    onSelect: () => { if (canRewind) rewind(item) },
  })
  return <ContextMenuPopup open={{ ...desktop, items }} onClose={close} />
}

export const UserMessage = memo(function UserMessage({ row, showFork, buttonActions }: { row: Extract<Row, { type: 'user' }>; showFork?: boolean; buttonActions?: ForkButtonActions }) {
  const { item } = row
  const rewind = useContext(ChatRewind)
  const [desktop, setDesktop] = useState<{ x: number; y: number; request: number }>()
  const menuRequest = useRef(0)
  const secondaryMouse = useRef(false)
  const [editor, setEditor] = useState<{ uuid: string; ts: string; value: string; sending?: boolean }>()
  const edit = () => setEditor({ uuid: item.uuid, ts: item.ts, value: item.text })
  if (editor && editor.uuid === item.uuid && editor.ts === item.ts) {
    const submit = async () => {
      if (!buttonActions || editor.sending || !editor.value.trim()) return
      setEditor({ ...editor, sending: true })
      const done = await buttonActions.run(item, editor.value)
      setEditor(done ? undefined : editor)
    }
    return (
      <div className="ml-auto flex w-full max-w-3xl flex-col items-end gap-2">
        <textarea autoFocus aria-label="Edit message" value={editor.value} disabled={editor.sending}
          rows={Math.min(12, Math.max(3, editor.value.split('\n').length + Math.floor(editor.value.length / 64)))}
          className="w-full resize-y rounded-2xl border border-line-strong bg-bubble px-4 py-3 text-[16px] leading-relaxed text-fg focus:outline-accent sm:text-[15px]"
          onChange={e => setEditor({ ...editor, value: e.target.value })}
          onKeyDown={e => { if (e.key === 'Escape' && !e.nativeEvent.isComposing && !editor.sending) setEditor(undefined) }} />
        <div className="flex flex-wrap items-center justify-end gap-2">
          <span className="text-xs text-fg-3">Sends in a new fork</span>
          <Button size="sm" disabled={editor.sending} onClick={() => setEditor(undefined)}>Cancel</Button>
          <Button size="sm" variant="primary" loading={editor.sending} disabled={!buttonActions || !editor.value.trim()} onClick={submit}>Submit</Button>
        </div>
      </div>
    )
  }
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
        onPointerDown={event => { secondaryMouse.current = event.pointerType === 'mouse' && event.button === 2 }}
        onPointerCancel={() => { secondaryMouse.current = false }}
        onTouchStart={() => { secondaryMouse.current = false }}
        onContextMenu={(e) => {
          // WebView can report long presses as a mouse contextmenu, including
          // after the bubble remounts on Cancel. Require the actual right press.
          const rightClick = secondaryMouse.current
          secondaryMouse.current = false
          // Keep the document-level fallback out of native text selection.
          e.stopPropagation()
          if (!rightClick || e.button !== 2 || (e.nativeEvent as PointerEvent).pointerType === 'touch') return
          if (!e.defaultPrevented && !e.shiftKey) {
            setDesktop({ x: e.clientX, y: e.clientY, request: ++menuRequest.current })
            e.preventDefault()
          }
        }}
        className={clsx(
          'select-text relative min-w-0 max-w-[88%] whitespace-pre-wrap break-words rounded-3xl bg-bubble px-4 py-2.5 text-[15px] leading-[1.55] sm:max-w-[78%]',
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
      {desktop && (
        <MessageActions key={JSON.stringify([item.uuid, item.ts, desktop.request])} item={item} edit={edit} showFork={showFork} desktop={desktop} close={() => setDesktop(undefined)} />
      )}
      <div className="mt-1 flex min-h-6 max-w-full flex-wrap items-center justify-end gap-x-1 px-1 text-[12px] text-fg-3">
        {item.queued && <span className="mr-1">Sent while the agent was working ·</span>}
        <div className="flex max-w-full flex-wrap items-center justify-end gap-x-0.5 whitespace-nowrap sm:gap-x-1">
          <span>{messageTime(item.ts)}</span>
          {showFork && <ForkButton key={JSON.stringify([item.uuid, item.ts])} point={item} actions={buttonActions} rewind={rewind} edit={edit} />}
          <CopyButton text={item.text} />
          <button type="button" title="More message actions" aria-label="More message actions" aria-haspopup="menu"
            aria-expanded={!!desktop} className="grid size-7 shrink-0 place-items-center rounded-md hover:bg-hover hover:text-fg"
            onClick={event => {
              event.stopPropagation()
              const rect = event.currentTarget.getBoundingClientRect()
              setDesktop({ x: rect.left + rect.width / 2, y: rect.bottom, request: ++menuRequest.current })
            }}>
            <Ellipsis className="size-4" />
          </button>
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
          <div className="mt-1 flex min-h-7 flex-wrap items-center gap-x-1 whitespace-nowrap text-[12px] text-fg-3">
            {text && (showFork && row.reply
              ? <ForkButton key={JSON.stringify([row.reply.uuid, row.reply.ts, row.open])} point={row.reply}
                  actions={endsInText ? buttonActions : undefined}
                  before={(run, checking, recheck) => <ReplyActions text={text} run={run} checking={checking} recheck={recheck} />} />
              : <ReplyActions text={text} />)}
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
