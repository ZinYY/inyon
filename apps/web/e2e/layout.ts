// bun e2e/layout.ts — opens the built app (dist/) in Chromium at phone and desktop widths, light and dark, fed
// made-up data, and fails when text drawn by the composer or a sent shell command leaves its box.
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
const sessionId = 'san-diego-walk'
const host = {
  config: { id: 'box', name: 'studio', kind: 'local' }, status: 'online', hostname: 'studio', integration: 'installed', tmux: 'ok',
  agents: ['claude'], signedIn: ['claude'], os: 'Linux', latencyMs: 30, updatedAt: now, lastSeen: now,
  sessions: [{ id: '$1', name: 'app', attached: 0, windows: [{ id: '@1', index: 1, name: '', active: true, activity: now / 1000, panes: [
    { id: '%1', index: 0, active: true, command: 'claude', cwd: '/home/sam/app', title: '✳ Fix the login test', width: 80, height: 40, dead: false, agent: { sessionId, kind: 'claude', pid: 1, state: 'idle', mode: 'default' } },
  ] }] }],
}
const ts = new Date(now).toISOString()
const longCommand = 'git log --oneline --graph --decorate --all --since="two weeks ago" -- apps/web/src/components/chat/Composer.tsx apps/web/src/components/chat/Messages.tsx'
const items = [
  { kind: 'user', seq: 1, uuid: 'u1', ts, text: 'ls -la', images: 0, shell: true },
  { kind: 'command', seq: 2, uuid: 'u2', ts, name: '!', args: 'ls -la', output: 'total 48\n-rw-r--r-- 1 sam sam 812 package.json' },
  { kind: 'user', seq: 3, uuid: 'u3', ts, text: longCommand, images: 0, shell: true },
  { kind: 'user', seq: 4, uuid: 'u4', ts, text: 'for f in *.ts; do\n  echo "$f"\ndone', images: 0, shell: true },
  { kind: 'user', seq: 5, uuid: 'u5', ts, text: 'A San Diego sunset walk?', queued: true, images: 0 },
  { kind: 'assistant', seq: 6, uuid: 'u6', ts, msgId: 'm', block: { type: 'text', text: 'Try Sunset Cliffs.' } },
  { kind: 'turn_end', seq: 7, uuid: 'u7', ts, durationMs: 1108000 },
]
const info = { sessionId, hostId: 'box', paneId: '%1', running: true, agent: 'claude', queue: [], tasks: [], subagents: [], artifacts: [], stats: { turns: 3, compactions: 0 } }
const typed = { short: '!ls -la', long: `!${longCommand}`, multi: '!for f in *.ts; do\n  echo "$f"\ndone' }

const browser = await chromium.launch(process.env.CHROME ? { executablePath: process.env.CHROME } : {})
const problems: string[] = []
let checks = 0
try {
  for (const width of [320, 375, 390, 430, 1280])
    for (const scheme of ['light', 'dark'] as const) {
      const ctx = await browser.newContext({ ...devices[width >= 640 ? 'Desktop Chrome' : 'iPhone 13'], viewport: { width, height: 760 }, colorScheme: scheme, reducedMotion: scheme === 'light' ? 'reduce' : 'no-preference' })
      await ctx.route(/\/api\//, (r) => r.fulfill({ json: {} }))
      await ctx.route('**/api/session', (r) => r.fulfill({ json: { authed: true } }))
      let mutations = 0
      await ctx.route('**/fork-before', (r) => { mutations++; return r.abort() })
      await ctx.route('**/rewind', (r) => { mutations++; return r.abort() })
      await ctx.route('**/fork-before/check', (r) => r.fulfill({ json: { canFork: true, canRewind: true, rewindable: [true, true, true], available: [true, true, true] } }))
      await ctx.routeWebSocket(/\/ws(\?|$)/, (ws) =>
        ws.onMessage((m) => {
          const msg = JSON.parse(String(m))
          if (msg.t === 'sub.overview') ws.send(JSON.stringify({ t: 'overview', hosts: [host] }))
          if (msg.t === 'sub.chat') ws.send(JSON.stringify({ t: 'chat.reset', key: `${msg.host}:${msg.pane}`, info, items, hasMore: false }))
        }),
      )
      const page = await ctx.newPage()
      await page.goto(`${base}/m/box/p/1`)
      const box = page.getByRole('textbox', { name: /^Message/ })
      await box.waitFor()
      await page.locator('.bg-bubble.font-mono').nth(2).waitFor()
      const times = page.getByText(/^\d{4}\/\d{2}\/\d{2} \d{2}:\d{2}$/)
      await times.nth(1).waitFor({ timeout: 3000 })
      const clipped = await times.evaluateAll((els) => els.some((el) => {
        const box = el.closest('.group')!.getBoundingClientRect()
        return Array.from(el.parentElement!.children).some((part) => {
          const r = part.getBoundingClientRect()
          return r.left < box.left - 8 || r.right > box.right + 1 || r.bottom > box.bottom + 1 || part.getClientRects().length !== 1
        })
      }))
      if (clipped || !await page.getByText('· worked 18m 28s').isVisible()) problems.push(`${width}px ${scheme}: timestamp or duration clipped`)
      const prompt = page.getByText('A San Diego sunset walk?')
      const toolbar = page.getByRole('toolbar', { name: 'Message actions' })
      const activate = (el: typeof prompt) => width >= 640 ? el.click({ timeout: 3500 }) : el.tap({ timeout: 3500 })
      await page.mouse.move(0, 0)
      const hidden = await times.evaluateAll(els => els.some(el => {
        for (let parent = el.parentElement; parent && !parent.classList.contains('group'); parent = parent.parentElement) {
          if (getComputedStyle(parent).opacity === '0') return true
        }
        return false
      }))
      if (hidden) problems.push(`${width}px ${scheme}: footer requires hover`)
      await activate(prompt)
      if (await toolbar.isVisible()) problems.push(`${width}px ${scheme}: single tap opened actions`)
      await activate(prompt)
      if (await toolbar.isVisible() || await page.getByRole('menu').isVisible()) problems.push(`${width}px ${scheme}: double tap opened actions`)
      for (const label of ['Fork before this message', 'Fork after this reply', 'Rewind to here']) {
        await activate(page.getByRole('button', { name: label, exact: true }).last())
        const dialog = page.getByRole('dialog')
        await dialog.getByText(label+'?', { exact: true }).waitFor({ timeout: 3000 })
        const bounds = await dialog.boundingBox()
        if (!bounds || bounds.x < -1 || bounds.x + bounds.width > width + 1 || bounds.y < -1 || bounds.y + bounds.height > 761) {
          problems.push(`${width}px ${scheme}: confirmation outside viewport`)
        }
        await activate(dialog.getByRole('button', { name: 'Cancel' }))
        await dialog.waitFor({ state: 'hidden', timeout: 3000 })
      }
      await activate(page.getByRole('button', { name: 'More message actions' }).last())
      await page.getByRole('menuitem', { name: 'Fork' }).waitFor({ timeout: 3000 })
      await page.getByRole('menuitem', { name: 'Edit', exact: true }).click()
      await page.getByRole('textbox', { name: 'Edit message' }).fill('Where to see the San Diego sunset?')
      await activate(page.getByRole('button', { name: 'Cancel', exact: true }))
      await prompt.waitFor({ timeout: 3000 })
      if (width < 640) {
        await prompt.dispatchEvent('pointerdown', { pointerType: 'touch', button: 0, isPrimary: true })
        await prompt.dispatchEvent('contextmenu', { pointerType: 'mouse', button: 2 })
        if (await page.getByRole('menu').isVisible()) problems.push(`${width}px ${scheme}: long press after cancel opened actions`)
        await prompt.click({ button: 'right' })
        await page.getByRole('menuitem', { name: 'Rewind', exact: true }).waitFor({ timeout: 3000 })
        await page.keyboard.press('Escape')
        checks += 2
      }
      if (mutations) problems.push(`${width}px ${scheme}: cancellation attempted a fork`)
      checks += 8
      for (const [name, text] of Object.entries(typed)) {
        await box.fill(text)
        await page.waitForTimeout(100)
        // every line of text inside the composer clears its edges and its rounded corners
        const out: string[] = await page.evaluate(() => {
          const ta = document.querySelector('textarea[aria-label^="Message"]')!
          const frame = ta.closest('.rounded-3xl')!
          const b = frame.getBoundingClientRect()
          const r = parseFloat(getComputedStyle(frame).borderTopLeftRadius)
          const bad: string[] = []
          const walker = document.createTreeWalker(frame, NodeFilter.SHOW_TEXT)
          for (let n = walker.nextNode(); n; n = walker.nextNode()) {
            if (!n.textContent?.trim()) continue
            const range = document.createRange()
            range.selectNodeContents(n)
            for (const q of range.getClientRects()) {
              if (!q.width) continue
              const corner = (x: number, cx: number) => q.top < b.top + r && Math.hypot(x - cx, q.top - (b.top + r)) > r
              if (q.top < b.top || q.left < b.left || q.right > b.right || (q.left < b.left + r && corner(q.left, b.left + r)) || (q.right > b.right - r && corner(q.right, b.right - r)))
                bad.push(n.textContent.trim().slice(0, 40))
            }
          }
          return bad
        })
        checks++
        for (const t of out) problems.push(`${width}px ${scheme}, ${name} command: "${t}" leaves the composer`)
      }
      // sent shell commands wrap inside their bubble and keep their lines
      const bubbles = await page.locator('.bg-bubble.font-mono').evaluateAll((els) =>
        els.map((el) => ({ text: el.textContent!.slice(0, 30), over: el.scrollWidth - el.clientWidth, keepsLines: getComputedStyle(el).whiteSpace.startsWith('pre') })),
      )
      checks++
      for (const b of bubbles) {
        if (b.over > 0) problems.push(`${width}px ${scheme}: shell command "${b.text}" runs ${b.over}px out of its bubble`)
        if (!b.keepsLines) problems.push(`${width}px ${scheme}: shell command "${b.text}" loses its line breaks`)
      }
      await ctx.close()
    }
} finally {
  await browser.close()
  server.stop(true)
}

if (problems.length) {
  console.error(problems.join('\n'))
  process.exit(1)
}
console.log(`layout: ${checks} checks at 320–430px and 1280px, light and dark, all inside their boxes`)
