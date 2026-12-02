import { appHref, publicFile } from './base.ts'

const shown = new Map<string, Notification>()
const pending = new Map<string, Promise<unknown>>()

async function worker(): Promise<ServiceWorkerRegistration | undefined> {
  if (!('serviceWorker' in navigator)) return undefined
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    return await Promise.race([navigator.serviceWorker.ready, new Promise<undefined>((resolve) => { timer = setTimeout(() => resolve(undefined), 2000) })])
  } catch { return undefined }
  finally { clearTimeout(timer) }
}

/** Serialize replacement and dismissal: answering while the worker wakes cannot leave a
 * late, stale question in the system notification shade. Independent sessions don't wait. */
function ordered<T>(tag: string, action: () => Promise<T>): Promise<T> {
  const task = (pending.get(tag) ?? Promise.resolve()).catch(() => {}).then(action)
  pending.set(tag, task)
  void task.finally(() => { if (pending.get(tag) === task) pending.delete(tag) }).catch(() => {})
  return task
}

async function clear(tag: string, reg?: ServiceWorkerRegistration) {
  shown.get(tag)?.close()
  shown.delete(tag)
  for (const n of await reg?.getNotifications?.({ tag }) ?? []) n.close()
}

export function closeBrowserNotification(tag: string) {
  return ordered(tag, async () => { await clear(tag, await worker()) }).catch(() => {})
}

/** Persistent notifications work in Android PWAs as well as desktop browsers. The
 * constructor is only a fallback for desktop browsers without an active worker. */
export function showBrowserNotification(title: string, body: string, href: string, tag: string, kind = 'done'): Promise<boolean> {
  return ordered(tag, async () => {
    if (typeof Notification === 'undefined' || Notification.permission !== 'granted') return false
    const reg = await worker()
    const options: NotificationOptions = {
      body, tag, icon: publicFile('icon-192.png'), badge: publicFile('badge-96.png'),
      data: { href, noticeKey: JSON.stringify([kind, title, body]), at: Date.now() },
    }
    try {
      if (reg?.showNotification) {
        const old = await reg.getNotifications?.({ tag }) ?? []
        if (old.some((n) => n.data?.noticeKey === options.data.noticeKey && Date.now() - n.data.at < 10_000)) return true
        await reg.showNotification(title, options)
        return true
      }
      await clear(tag)
      const n = new Notification(title, options)
      shown.set(tag, n)
      n.onclose = () => { if (shown.get(tag) === n) shown.delete(tag) }
      n.onclick = () => {
        void closeBrowserNotification(tag)
        window.focus()
        window.history.pushState({}, '', appHref(href))
        window.dispatchEvent(new PopStateEvent('popstate'))
      }
      return true
    } catch { return false }
  })
}
