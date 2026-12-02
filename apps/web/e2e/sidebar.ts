// bun e2e/sidebar.ts — verifies navigation widths and mobile dismissal with disposable fixtures.
// Run `bun run build` first. CHROME=/path/to/chrome uses a browser other than Playwright's own.
import path from 'node:path'
import { chromium, devices } from 'playwright'

const dist = path.join(import.meta.dir, '../dist')
const server = Bun.serve({
  port: 0,
  async fetch(req) {
    const f = Bun.file(path.join(dist, new URL(req.url).pathname))
    // the app routes every other path itself
    return new Response((await f.exists()) && !new URL(req.url).pathname.endsWith('/') ? f : Bun.file(path.join(dist, 'index.html')))
  },
})
const base = `http://127.0.0.1:${server.port}`

const now = Date.now()
const host = {
  config: { id: 'box', name: 'studio', kind: 'local' }, status: 'online', hostname: 'studio', integration: 'installed', tmux: 'ok',
  agents: ['claude'], signedIn: ['claude'], os: 'Linux', latencyMs: 30, updatedAt: now, lastSeen: now,
  sessions: [{ id: '$1', name: 'app', attached: 0, windows: [{ id: '@1', index: 1, name: '', active: true, activity: now / 1000, panes: [
    { id: '%1', index: 0, active: true, command: 'claude', cwd: '/home/sam/app', title: '✳ Fix the login test', width: 80, height: 40, dead: false, agent: { kind: 'claude', pid: 1, state: 'idle', mode: 'default' } },
  ] }] }],
}

const browser = await chromium.launch(process.env.CHROME ? { executablePath: process.env.CHROME } : {})
const check = (value: unknown, message: string) => { if (!value) throw new Error(message) }
try {
  for (const width of [320, 390, 768, 1440]) {
    const ctx = await browser.newContext({ viewport: { width, height: 850 }, reducedMotion: 'reduce', isMobile: width < 768, hasTouch: width < 768 })
    await ctx.route(/\/api\//, (r) => r.fulfill({ json: {} }))
    await ctx.route('**/api/session', (r) => r.fulfill({ json: { authed: true } }))
    await ctx.routeWebSocket(/\/ws(\?|$)/, (ws) => ws.onMessage((m) => {
      const msg = JSON.parse(String(m))
      if (msg.t === 'sub.overview') ws.send(JSON.stringify({ t: 'overview', hosts: [host] }))
    }))
    const page = await ctx.newPage()
    await page.goto(base)
    if (width >= 768) {
      await page.getByRole('button', { name: 'Collapse sidebar', exact: true }).click()
      const rail = page.getByRole('complementary', { name: 'Collapsed sidebar' })
      check((await rail.boundingBox())?.width === 64, 'Desktop rail should be 64 px')
      await rail.getByRole('link', { name: /Fix the login test/ }).waitFor()
      await page.reload()
      await page.getByRole('button', { name: 'Expand sidebar' }).click()
      check((await page.getByRole('complementary', { name: 'Sidebar', exact: true }).boundingBox())!.width >= 240, 'Expanded sidebar missing')
    } else {
      check(!(await page.getByRole('complementary').first().isVisible()), 'Mobile must not have a permanent rail')
      const open = page.getByRole('button', { name: 'Open sidebar', exact: true })
      await open.click()
      const drawer = page.getByRole('dialog', { name: 'Navigation' })
      const box = (await drawer.boundingBox())!
      check(Math.abs(box.width / width - 2 / 3) < 0.01, 'Mobile drawer must cover two thirds')
      check(await drawer.evaluate(el => el.scrollWidth <= el.clientWidth), 'Drawer content overflows')
      await page.screenshot({ path: `/tmp/inyon-sidebar-${width}.png` })
      await page.mouse.click(width - 8, 150)
      await drawer.waitFor({ state: 'hidden' })
      await open.click()
      await drawer.getByRole('button', { name: 'Close sidebar', exact: true }).click()
      await drawer.waitFor({ state: 'hidden' })
      await open.click()
      await page.keyboard.press('Escape')
      await drawer.waitFor({ state: 'hidden' })
      await open.click()
      await drawer.getByRole('link', { name: /Fix the login test/ }).click()
      await drawer.waitFor({ state: 'hidden' })
      await page.waitForURL('**/m/box/p/1')
      await open.waitFor({ state: 'hidden' })
      check(!await page.getByRole('complementary').first().isVisible(), 'Session must not retain a rail')
    }
    check(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Page overflows horizontally')
    console.log(`Sidebar ${width}px: passed`)
    await ctx.close()
  }
} finally { await browser.close(); server.stop() }
