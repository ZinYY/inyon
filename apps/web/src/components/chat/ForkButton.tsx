import { useEffect, useRef, useState, type ReactNode } from 'react'
import { GitFork, Loader2, RefreshCw, RotateCcw, Pencil } from 'lucide-react'
import type { AgentKind } from '@inyon/protocol'
import type { UserItem } from '../../lib/chat.ts'
import { api } from '../../lib/api.ts'

export type ReplyPoint = { uuid: string; ts: string }
type MessagePoint = UserItem | ReplyPoint
type Entry = { point: MessagePoint; show: (allowed: boolean | null, rewindable?: boolean) => void }

// One observer per conversation. Batch only nearby footers, including those
// revealed by paging back. Don't send the reply body or draft to the server.
export function forkChecks(host: string, pane: string, agent: AgentKind, sessionId: string) {
  const watching = new Map<Element, Entry>()
  const pending = new Set<Entry>()
  let observer: IntersectionObserver | undefined
  let timer: ReturnType<typeof setTimeout> | undefined
  let busy = false
  function schedule() {
    if (!busy && !timer && pending.size) timer = setTimeout(drain, 80)
  }
  async function drain() {
    timer = undefined
    const batch = [...pending].slice(0, 32)
    if (!batch.length) return
    busy = true
    for (const entry of batch) pending.delete(entry)
    try {
      await check(batch)
    } finally {
      busy = false
      schedule()
    }
  }
  async function check(batch: Entry[]) {
    try {
      const [first, ...rest] = batch
      const { available, rewindable } = await api.checkForks(host, pane, {
        agent, sessionId, message: first.point.uuid, ts: first.point.ts,
        afterReply: !('kind' in first.point),
        inputIndices: batch.flatMap(({ point }, index) => 'kind' in point ? [index] : []),
        also: rest.map(({ point }) => [point.uuid, point.ts]),
      })
      batch.forEach((entry, i) => entry.show(typeof available?.[i] === 'boolean' ? available[i] : null, rewindable?.[i]))
    } catch {
      for (const entry of batch) entry.show(null)
    }
  }
  return (element: Element, point: MessagePoint, show: Entry['show'], immediate = false) => {
    const entry = { point, show }
    // Opening a menu must not wait for, or reuse, the viewport batch.
    if (immediate) {
      void check([entry])
      return
    }
    watching.set(element, entry)
    if (typeof IntersectionObserver === 'undefined') {
      pending.add(entry)
      schedule()
    } else {
      observer ??= new IntersectionObserver((events) => {
        for (const event of events) {
          const target = watching.get(event.target)
          if (target) event.isIntersecting ? pending.add(target) : pending.delete(target)
        }
        schedule()
      }, { root: element.closest('[data-chat-scroll]'), rootMargin: '320px 0px' })
      observer.observe(element)
    }
    return () => {
      watching.delete(element)
      observer?.unobserve(element)
      pending.delete(entry)
      if (!watching.size) {
        observer?.disconnect()
        observer = undefined
        clearTimeout(timer)
        timer = undefined
      }
    }
  }
}

export type ForkButtonActions = {
  observe: ReturnType<typeof forkChecks>
  run: (point: MessagePoint, edit?: string) => void | Promise<boolean | undefined>
}

export function ActionIcon({ disabled, icon: Icon }: { disabled: boolean; icon: typeof Pencil }) {
  return (
    <span className="relative inline-flex size-4">
      <Icon className="size-4" />
      {disabled && <span aria-hidden className="absolute left-1/2 top-1/2 h-[2px] w-[19px] -translate-x-1/2 -translate-y-1/2 rotate-45 rounded-full bg-current" />}
    </span>
  )
}

export function ForkButton({ point, actions, rewind, edit, before }: {
  before?: (run: (() => void) | undefined, checking: boolean, recheck: () => void) => ReactNode
  point: MessagePoint; actions?: ForkButtonActions; rewind?: (item: UserItem) => void; edit?: () => void
}) {
  const ref = useRef<HTMLButtonElement>(null)
  const [revision, setRevision] = useState(0)
  const [check, setCheck] = useState<{ owner: ForkButtonActions; revision: number; allowed: boolean | null; rewindable?: boolean }>()
  const allowed = actions && check?.owner === actions && check.revision === revision ? check.allowed : undefined
  useEffect(() => {
    if (!actions) {
      setCheck(undefined)
      return
    }
    const button = ref.current
    if (!button || allowed !== undefined) return
    let active = true
    let timer: ReturnType<typeof setTimeout> | undefined
    let stop: (() => void) | undefined
    const delays = revision ? [] : [600, 2000]
    const watch = () => {
      stop = actions.observe(button, point, (value, rewindable) => {
        if (!active) return
        stop?.()
        // A failed request is not a negative eligibility decision. Rejoin the
        // viewport batch for each retry; never retry the fork itself.
        if (value === null && delays.length) timer = setTimeout(watch, delays.shift())
        else setCheck({ owner: actions, revision, allowed: value, rewindable })
      }, revision > 0)
    }
    watch()
    return () => { active = false; clearTimeout(timer); stop?.() }
  }, [actions, point.uuid, point.ts, allowed, revision])
  const checking = !!actions && allowed === undefined
  const retry = allowed === null
  const label = retry ? 'Retry fork check' : checking ? 'Checking fork…' : 'kind' in point
    ? (allowed ? 'Fork before this message' : 'Cannot fork this message')
    : (allowed ? 'Fork after this reply' : 'Cannot fork this reply')
  const canRewind = !!rewind && !!actions && check?.owner === actions && check.rewindable === true
  const rewindLabel = checking && rewind ? 'Checking rewind…' : canRewind ? 'Rewind to here' : 'Cannot rewind this message'
  const editLabel = checking ? 'Checking edit…' : allowed ? 'Edit message' : 'Cannot edit this message'
  const style = 'inline-flex items-center justify-center rounded-md px-1.5 py-1 text-fg-3 enabled:hover:bg-hover enabled:hover:text-fg disabled:cursor-default disabled:opacity-50'
  // The menu and inline button always use the same latest check.
  const run = allowed && actions ? () => { void actions.run(point) } : undefined
  return (<>
    {before?.(run, checking, () => setRevision(n => n + 1))}
    {edit && (
      <button type="button" title={editLabel} aria-label={editLabel} disabled={!allowed} className={style}
        onClick={(event) => { event.stopPropagation(); if (allowed) edit() }}>
        {checking ? <Loader2 className="size-4 animate-spin" /> : <ActionIcon icon={Pencil} disabled={!allowed} />}
      </button>
    )}
    <button type="button" ref={ref} title={label} aria-label={label} disabled={!allowed && !retry}
      className={style}
      onClick={(event) => {
        event.stopPropagation()
        if (retry) setCheck(undefined)
        else run?.()
      }}>
      {retry ? <RefreshCw className="size-4" /> : checking ? <Loader2 className="size-4 animate-spin" /> : (
        <ActionIcon icon={GitFork} disabled={!allowed} />
      )}
    </button>
    {'kind' in point && (
      <button type="button" title={!rewind && check?.rewindable ? 'Wait for the session to be idle' : rewindLabel} aria-label={rewindLabel} disabled={!canRewind}
        className={style}
        onClick={(event) => {
          event.stopPropagation()
          if (canRewind) rewind(point)
        }}>
        {checking && rewind ? <Loader2 className="size-4 animate-spin" /> : <ActionIcon icon={RotateCcw} disabled={!canRewind} />}
      </button>
    )}
  </>)
}
