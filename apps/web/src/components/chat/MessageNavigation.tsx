import { useCallback, useLayoutEffect, useRef, useState, type RefObject } from 'react'
import { ArrowUp, LoaderCircle } from 'lucide-react'

const inset = 12

type Options = {
  scroll: RefObject<HTMLDivElement | null>
  list: RefObject<HTMLDivElement | null>
  follow: RefObject<boolean>
  session: string
  enabled: boolean
  hasMore: boolean
  loading: boolean
  first?: string | number
  loadMore: () => void
  saveAnchor: () => void
  latest: () => void
  content: unknown
}

export function useMessageNavigation({ scroll, list, follow, session, enabled, hasMore, loading, first, loadMore, saveAnchor, latest, content }: Options) {
  const [visible, setVisible] = useState(false)
  const [hasNext, setHasNext] = useState(false)
  const last = useRef<HTMLElement | null>(null)
  const padded = useRef(false)
  const [searching, setSearching] = useState(false)
  const page = useRef<{ first: string | number; before?: string } | null>(null)
  const target = useRef<HTMLElement | null>(null)
  const frame = useRef(0)
  const active = useRef(false)
  const cancel = useCallback(() => {
    if (!active.current) return
    cancelAnimationFrame(frame.current)
    page.current = target.current = null
    active.current = false
    setSearching(false)
  }, [])

  // A short final reply otherwise prevents the last question from reaching the
  // top. Extra space only exists while reading past the natural scroll limit.
  const resetTail = useCallback(() => {
    if (padded.current && scroll.current) scroll.current.style.removeProperty('padding-bottom')
    padded.current = false
  }, [scroll])
  const fitTail = useCallback((row?: HTMLElement) => {
    const el = scroll.current
    if (!el || !el.firstElementChild) return
    const y = row ? row.getBoundingClientRect().top - inset : el.getBoundingClientRect().top
    const extra = Math.ceil(y + el.clientHeight - el.firstElementChild.getBoundingClientRect().bottom)
    if (extra <= 0) resetTail()
    else {
      padded.current = true
      el.style.paddingBottom = extra + 'px'
    }
  }, [scroll, resetTail])

  // Only the first and last prompt need to be measured during normal scrolling.
  const update = useCallback(() => {
    const el = scroll.current
    if (!el) return
    if (padded.current && !target.current) fitTail()
    const top = el.getBoundingClientRect().top + inset
    const oldest = !hasMore && list.current?.querySelector<HTMLElement>('[data-user-message]')
    setVisible(hasMore || el.scrollTop > 0 && !!oldest && oldest.getBoundingClientRect().top < top - 2)
    setHasNext(!!last.current && last.current.getBoundingClientRect().top > top + 2)
  }, [scroll, list, hasMore, fitTail])

  useLayoutEffect(() => {
    const prompts = list.current?.querySelectorAll<HTMLElement>('[data-user-message]')
    last.current = prompts?.[prompts.length - 1] ?? null
    update()
  }, [list, content, first, update])

  useLayoutEffect(() => {
    const el = scroll.current
    if (!el) return
    el.addEventListener('scroll', update, { passive: true })
    for (const name of ['wheel', 'touchstart', 'pointerdown', 'keydown']) el.addEventListener(name, cancel, { passive: true })
    return () => {
      el.removeEventListener('scroll', update)
      for (const name of ['wheel', 'touchstart', 'pointerdown', 'keydown']) el.removeEventListener(name, cancel)
    }
  }, [scroll, update, cancel])
  useLayoutEffect(() => {
    cancel()
    return () => cancelAnimationFrame(frame.current)
  }, [session, enabled, cancel])
  useLayoutEffect(() => { resetTail() }, [session, resetTail])

  const navigate = (forward: boolean, before?: string) => {
    const el = scroll.current
    const goToLatest = () => {
      cancel()
      resetTail()
      latest()
    }
    if (!el || !list.current || !enabled) return forward ? goToLatest() : undefined
    const prompts = list.current.querySelectorAll<HTMLElement>('[data-user-message]')
    // A second tap during motion advances from the intended landing point.
    // Keep the intended boundary even when another tap interrupted an animation
    // and the next page contains only tools or assistant output.
    const previous = before ? Array.from(prompts).find(p => p.dataset.userMessage === before) : target.current
    const edge = (previous?.isConnected ? previous.getBoundingClientRect().top : el.getBoundingClientRect().top + inset) + (forward ? 2 : -2)
    let lo = 0, hi = prompts.length
    while (lo < hi) {
      const mid = (lo + hi) >>> 1
      const y = prompts[mid].getBoundingClientRect().top
      if (forward ? y <= edge : y < edge) lo = mid + 1
      else hi = mid
    }
    const row = forward ? prompts[lo] : prompts[lo - 1] ?? (!hasMore && before ? previous : null)
    if (!row) {
      if (forward) return goToLatest()
      if (!hasMore || first === undefined) {
        if (!target.current) cancel()
        return
      }
      cancel()
      follow.current = false
      page.current = { first, before: previous?.dataset.userMessage }
      active.current = true
      setSearching(true)
      if (!loading) loadMore()
      return
    }
    cancel()
    follow.current = false
    active.current = true
    target.current = row
    if (forward) fitTail(row)
    const distance = () => row.getBoundingClientRect().top - el.getBoundingClientRect().top - inset
    const duration = window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 0 : Math.min(450, 240 + Math.abs(distance()) * 0.08)
    const start = performance.now()
    let remaining = 1
    // Re-measure just the target each frame so reflow during a jump is absorbed
    // into the remaining motion. Never scroll the document or the terminal.
    const tick = (now: number) => {
      if (!row.isConnected || follow.current) return cancel()
      const next = duration ? Math.max(0, 1 - Math.max(0, now - start) / duration) ** 3 : 0
      el.scrollTop += distance() * (1 - next / remaining)
      remaining = next
      if (next > 0) frame.current = requestAnimationFrame(tick)
      else {
        target.current = null
        saveAnchor()
        update()
        // Let the last scroll event pass before allowing near-top prefetch.
        frame.current = requestAnimationFrame(() => { active.current = false })
      }
    }
    frame.current = requestAnimationFrame(tick)
  }

  // Run after the chat's layout effect has restored the reading position.
  useLayoutEffect(() => {
    update()
    if (page.current === null || loading) return
    const pending = page.current
    if (first === pending.first) return cancel() // timeout or no progress
    // Yield between pages, including Devin's local batches. Only a newly
    // prepended row can be the previous prompt after this request.
    page.current = null
    frame.current = requestAnimationFrame(() => navigate(false, pending.before))
  }, [first, loading, update, enabled, session])

  const button = enabled && (visible || searching) && (
    <button type="button" aria-label="Previous user message" title="Previous user message"
      aria-busy={searching} disabled={searching} onClick={() => navigate(false)}
      className="absolute -top-23 right-4 z-10 flex size-9 items-center justify-center rounded-full border border-line bg-elev text-fg-2 shadow-float hover:text-fg sm:right-6">
      {searching ? <LoaderCircle className="size-4 animate-spin" /> : <ArrowUp className="size-4" />}
    </button>
  )
  const nextLabel = enabled && hasNext ? 'Next user message' : 'Jump to latest'
  return { button, cancel, active, target, padded, resetTail, next: () => navigate(true), nextLabel }
}
