import { afterEach, expect, test } from 'bun:test'
import { closeBrowserNotification, showBrowserNotification } from './browserNotifications.ts'

const original = (window as any).Notification
const originalWorker = Object.getOwnPropertyDescriptor(navigator, 'serviceWorker')
afterEach(() => {
  if (original === undefined) { delete (window as any).Notification; delete (globalThis as any).Notification }
  else { (window as any).Notification = original; (globalThis as any).Notification = original }
  if (originalWorker) Object.defineProperty(navigator, 'serviceWorker', originalWorker)
  else delete (navigator as any).serviceWorker
})
function pwa() {
  let constructors = 0
  class MobileNotification {
    static permission = 'granted'
    constructor() { constructors++; throw new TypeError('Use ServiceWorkerRegistration.showNotification') }
  }
  ;(window as any).Notification = MobileNotification
  ;(globalThis as any).Notification = MobileNotification
  const notices: { title: string; tag: string; data: any; closed: boolean; close(): void }[] = []
  const reg = {
    showNotification: async (title: string, options: NotificationOptions) => { notices.push({ title, tag: options.tag!, data: options.data, closed: false, close() { this.closed = true } }) },
    getNotifications: async ({ tag }: { tag: string }) => notices.filter((n) => n.tag === tag && !n.closed),
  }
  Object.defineProperty(navigator, 'serviceWorker', { configurable: true, value: { ready: Promise.resolve(reg) } })
  return { reg, notices, constructors: () => constructors }
}

test('Android PWA uses the worker, deduplicates socket/push delivery, and dismisses an answered question', async () => {
  const b = pwa()
  expect(await showBrowserNotification('Ready', 'Enjoy the waterfront.', '/m/box/p/3', 'pwa-test', 'waiting')).toBe(true)
  expect(b.constructors()).toBe(0)
  expect(b.notices[0].data.href).toBe('/m/box/p/3')
  await showBrowserNotification('Ready', 'Enjoy the waterfront.', '/m/box/p/3', 'pwa-test', 'waiting')
  expect(b.notices).toHaveLength(1)
  await closeBrowserNotification('pwa-test')
  expect(b.notices[0].closed).toBe(true)
})

test('a question answered before worker startup cannot remain as a stale system alert', async () => {
  const b = pwa()
  let ready!: (reg: typeof b.reg) => void
  Object.defineProperty(navigator, 'serviceWorker', { configurable: true, value: { ready: new Promise((r) => { ready = r }) } })
  const showing = showBrowserNotification('Choose a route', 'Bay or beach?', '/', 'delayed-test', 'waiting')
  const closing = closeBrowserNotification('delayed-test')
  ready(b.reg)
  await showing; await closing
  expect(b.notices.every((n) => n.closed)).toBe(true)
})

test('permission and worker delivery failures report failure instead of false success', async () => {
  const b = pwa()
  ;(window as any).Notification.permission = 'denied'
  expect(await showBrowserNotification('Test', 'Test', '/', 'denied-test')).toBe(false)
  ;(window as any).Notification.permission = 'granted'
  b.reg.showNotification = async () => { throw new Error('disabled by system') }
  expect(await showBrowserNotification('Test', 'Test', '/', 'failed-test')).toBe(false)
  expect(b.constructors()).toBe(0)
})
