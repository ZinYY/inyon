import { WEB_URL } from '@inyon/protocol'
import { api } from './api.ts'
import { appHref } from './base.ts'
import { isNative } from './native.ts'
import { useStore } from './store.ts'
import { useSyncExternalStore } from 'react'

type PushState = { phase: 'idle' | 'checking' | 'registered' | 'error'; error?: string }
let pushState: PushState = { phase: 'idle' }
const listeners = new Set<() => void>()
const status = (s: PushState) => { pushState = s; for (const fn of listeners) fn() }
export const usePushStatus = () => useSyncExternalStore((fn) => { listeners.add(fn); return () => { listeners.delete(fn) } }, () => pushState)

/**
 * Notifications while Inyon is closed, in a browser or as an installed web app (the Android app
 * has its own). Once notifications are allowed, the page subscribes with the browser's push
 * service and hands the subscription to whoever sends: a hub sends itself, and in the web app each
 * paired computer does. No server of Inyon's is involved, and the push service sees only
 * ciphertext.
 *
 * A subscription is tied to one signing (VAPID) key, and every computer has to sign with the same
 * one, so this page makes the key and hands it out with the subscription. A computer that is
 * removed may keep both, so then the page makes a new key and subscription and hands them to the
 * computers left; the old subscription ends, and what the removed one kept is useless.
 */

/** Safari only has push for an app added to the Home Screen; elsewhere it needs HTTPS and a worker. */
export const pushSupported = () =>
  !isNative() && typeof window !== 'undefined' && window.isSecureContext && 'serviceWorker' in navigator && 'PushManager' in window && typeof Notification !== 'undefined'

const KEY = 'inyon.push-vapid'
const unb64u = (s: string) => Uint8Array.from(atob(s.replace(/-/g, '+').replace(/_/g, '/')), (c) => c.charCodeAt(0))

/** This browser's VAPID key, made once. The public half is 0x04 ‖ x ‖ y. */
async function vapidKey(): Promise<{ jwk: JsonWebKey; raw: Uint8Array<ArrayBuffer> }> {
  let jwk: JsonWebKey | undefined
  try {
    jwk = JSON.parse(localStorage.getItem(KEY) ?? 'null') ?? undefined
  } catch {}
  if (!jwk?.d) {
    const pair = (await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, true, ['sign'])) as CryptoKeyPair
    jwk = await crypto.subtle.exportKey('jwk', pair.privateKey)
    try {
      localStorage.setItem(KEY, JSON.stringify(jwk))
    } catch {}
  }
  const raw = new Uint8Array(65)
  raw[0] = 4
  raw.set(unb64u(jwk.x!), 1)
  raw.set(unb64u(jwk.y!), 33)
  return { jwk: { kty: 'EC', crv: 'P-256', d: jwk.d, x: jwk.x, y: jwk.y }, raw }
}

const same = (a: ArrayBuffer | null | undefined, b: Uint8Array) => !!a && a.byteLength === b.length && new Uint8Array(a).every((v, i) => v === b[i])

async function worker() {
  let timer: ReturnType<typeof setTimeout> | undefined
  try { return await Promise.race([navigator.serviceWorker.ready, new Promise<undefined>((r) => { timer = setTimeout(r, 10_000, undefined) })]) }
  finally { clearTimeout(timer) }
}

/** Subscribes (or reuses the subscription) and hands it over; the endpoint, or why not. */
export function enablePush(done = useStore.getState().settings.notifyDone, pages = useStore.getState().settings.notifyPages): Promise<{ endpoint?: string; error?: string }> {
  // one at a time: an older registration landing last would put back a switch just turned off
  const run = registering.then(async () => {
    status({ phase: 'checking' })
    const result = await register(done, pages)
    status(result.endpoint ? { phase: 'registered' } : { phase: 'error', error: result.error })
    return result
  })
  registering = run.catch(() => {})
  return run
}
let registering: Promise<unknown> = Promise.resolve()

async function register(done: boolean, pages: boolean): Promise<{ endpoint?: string; error?: string }> {
  if (!pushSupported()) return { error: 'unsupported' }
  if (Notification.permission !== 'granted') return { error: 'not allowed' }
  try {
    const reg = await worker()
    if (!reg) return { error: 'no service worker' }
    const key = await vapidKey()
    let sub = await reg.pushManager.getSubscription()
    // one made with another key can't be signed for: start over
    if (sub && !same(sub.options.applicationServerKey, key.raw)) {
      await sub.unsubscribe().catch(() => {})
      sub = null
    }
    sub ??= await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: key.raw })
    const json = sub.toJSON() as PushSubscriptionJSON
    await api.push({ subscription: json, vapid: { privateJwk: key.jwk, subject: WEB_URL }, done, pages })
    return { endpoint: sub.endpoint }
  } catch (err) {
    return { error: (err as Error).message || 'failed' }
  }
}

/** A new key and subscription, after a computer that had the old ones was removed. */
export async function rotatePush(done = useStore.getState().settings.notifyDone, waits = [5_000, 30_000, 120_000]) {
  try {
    localStorage.removeItem(KEY)
  } catch {}
  // the old subscription is gone by now, so a failed hand-over would leave no alerts at all until
  // the app opens again: try a few more times, then say so
  let r = await enablePush(done)
  for (const wait of waits) {
    if (!r.error || r.error === 'unsupported' || r.error === 'not allowed') return r
    await new Promise((ok) => setTimeout(ok, wait))
    r = await enablePush(done)
  }
  if (r.error) console.warn(`Couldn't hand the new push key to the computers: ${r.error}. Alerts come back the next time the app opens.`)
  return r
}

/** A test through the push service: how many senders delivered it (0 if push isn't on). */
export async function testPush() {
  const r = await enablePush()
  if (!r.endpoint) return 0
  return (await api.pushTest(r.endpoint).catch(() => ({ sent: 0 }))).sent
}

/** Hands the subscription over at start (subscriptions can change) and when the setting changes. */
export function watchPush() {
  if (!pushSupported()) return
  // a tapped notification, with the app already open: go to its session
  const opened = (e: MessageEvent) => {
    if (e.data?.t !== 'open' || typeof e.data.href !== 'string' || !/^\/(?![/\\])/.test(e.data.href)) return
    window.history.pushState({}, '', appHref(e.data.href))
    window.dispatchEvent(new PopStateEvent('popstate'))
  }
  navigator.serviceWorker.addEventListener('message', opened)
  let { notifyDone: done, notifyPages: pages } = useStore.getState().settings
  let authed = useStore.getState().authed
  let connected = useStore.getState().connected
  let last = 0, retries = 0
  let busy = false, stopped = false
  let timer: ReturnType<typeof setTimeout> | undefined
  const attempt = async (force = false) => {
    if (stopped || busy || useStore.getState().authed !== true || Notification.permission !== 'granted' || (!force && Date.now() - last < 60_000)) return
    clearTimeout(timer)
    last = Date.now()
    busy = true
    const result = await enablePush(done, pages)
    busy = false
    if (stopped) return
    if (result.error && !['unsupported', 'not allowed'].includes(result.error) && retries < 3) {
      timer = setTimeout(() => void attempt(true), [5000, 30000, 120000][retries++])
    } else if (!result.error) retries = 0
  }
  const resume = () => { if (document.visibilityState === 'visible') void attempt() }
  const online = () => { retries = 0; void attempt(true) }
  // a computer was removed (crates/inyon-phone/src/web.rs)
  const rotate = () => void rotatePush(done)
  window.addEventListener('inyon:push-rotate', rotate)
  window.addEventListener('online', online)
  window.addEventListener('focus', resume)
  document.addEventListener('visibilitychange', resume)
  void attempt(true)
  const unsubscribe = useStore.subscribe((s) => {
    const changed = s.settings.notifyDone !== done || s.settings.notifyPages !== pages
    const ready = (s.authed === true && authed !== true) || (s.connected && !connected)
    ;({ notifyDone: done, notifyPages: pages } = s.settings)
    authed = s.authed
    connected = s.connected
    if (changed) void enablePush(done, pages)
    else if (ready) { retries = 0; void attempt(true) }
  })
  return () => {
    stopped = true; clearTimeout(timer); unsubscribe()
    navigator.serviceWorker.removeEventListener('message', opened)
    window.removeEventListener('inyon:push-rotate', rotate)
    window.removeEventListener('online', online)
    window.removeEventListener('focus', resume)
    document.removeEventListener('visibilitychange', resume)
  }
}

