import { isBusy, type AgentPaneInfo, type NativeActivity, agentDef, type HostState, type PaneInfo, type SessionInfo, type WindowInfo } from '@inyon/protocol'
import { paneSlug } from './api.ts'

export type OverviewFilter = 'all' | 'working' | 'recent'
const FILTER_KEY = 'inyon.overview.filter'

/** Keep the selected view across navigation and reloads, independently per browser. */
export function loadOverviewFilter(): OverviewFilter {
  try {
    const value = localStorage.getItem(FILTER_KEY)
    if (value === 'working' || value === 'recent') return value
    if (value === 'idle') return 'recent'
  } catch {}
  return 'all'
}

export function saveOverviewFilter(value: OverviewFilter) {
  try { localStorage.setItem(FILTER_KEY, value) } catch {}
}

export interface PaneRef {
  host: HostState
  session: SessionInfo
  window: WindowInfo
  pane: PaneInfo
}

export function allPanes(hosts: HostState[]): PaneRef[] {
  const out: PaneRef[] = []
  for (const host of hosts)
    for (const session of host.sessions)
      for (const window of session.windows) for (const pane of window.panes) out.push({ host, session, window, pane })
  return out
}

const rank = { waiting: 0, working: 1, idle: 2, unknown: 3 }

export function agentPanes(hosts: HostState[]) {
  return allPanes(hosts)
    .filter((r) => r.pane.agent)
    .sort((a, b) => rank[a.pane.agent!.state] - rank[b.pane.agent!.state] || b.window.activity - a.window.activity)
}

export const paneHref = (host: string, pane: string, view?: 'terminal' | 'chat') =>
  `/m/${encodeURIComponent(host)}/p/${paneSlug(pane)}${view ? `?view=${view}` : ''}`

/** Title the agent gives its terminal ("✳ Fix login bug"), else the window name. */
export function paneTitle(r: PaneRef) {
  if (r.pane.companion) return 'Companion'
  if (r.pane.label) return r.pane.label
  const t = r.pane.title.replace(/^[^\w\s]\s+/u, '').trim()
  if (r.pane.agent && t && !/^(Claude Code|codex|opencode|gemini|agy|Antigravity)$/i.test(t) && t !== r.host.hostname) return t
  // a window tmux named after its shell (psmux on Windows names them "powershell") says nothing
  const auto = !r.window.name || r.window.name === r.pane.command || /^(powershell|pwsh|cmd|bash|zsh|sh|fish|node)$/i.test(r.window.name)
  if (r.pane.agent && auto) return r.pane.agent.custom ?? agentDef(r.pane.agent.kind)?.name ?? r.pane.command
  return r.window.name || r.pane.command
}

/** A terminal's tmux window name when someone named it (tmux's automatic name is the command). */
export function terminalName(r: PaneRef) {
  return r.window.name && r.window.name !== r.pane.command ? r.window.name : undefined
}

/** Hub-owned timestamps keep the filter consistent after reloads and across devices. */
export const RECENT_WORK_MS = 10 * 60_000
export const wasRecentlyWorking = (at: number | undefined, now: number) => at !== undefined && now - at < RECENT_WORK_MS
export const workingInOverview = (agent: AgentPaneInfo, now: number, online: boolean) =>
  (online && isBusy(agent)) || wasRecentlyWorking(agent.lastWorkingAt, now)
export function nativeInOverview(filter: OverviewFilter, rows: NativeActivity[], online: boolean, now: number) {
  const native = rows.filter((r) => !r.pane)
  if (filter !== 'working') return true
  return native.some((r) => (online && r.state === 'working') || wasRecentlyWorking(r.lastWorkingAt, now))
}
export function nextWorkExpiry(timestamps: (number | undefined)[], now: number) {
  const future = timestamps.flatMap((at) => at !== undefined && at + RECENT_WORK_MS > now ? [at + RECENT_WORK_MS] : [])
  return future.length ? Math.min(...future) : undefined
}

/** Prefer agent work over terminal redraws; tmux's timestamp is in seconds. */
export const recentPaneActivity = (r: PaneRef) => r.pane.agent?.lastWorkingAt ?? r.window.activity * 1000
export const recentNativeActivity = (rows: NativeActivity[]) =>
  rows.filter((r) => !r.pane).reduce((at, r) => Math.max(at, r.lastWorkingAt ?? r.updated * 1000), 0)
