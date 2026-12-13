import { hasNative, NativeIcon, nativeMenu } from './NativeConversations.tsx'
import { Fragment } from 'react'
import { Link, NavLink, useLocation, useNavigate } from 'react-router-dom'
import { VolumeX, LayoutGrid, Monitor, PanelsTopLeft, Plus, Search, Settings } from 'lucide-react'
import clsx from 'clsx'
import { isBusy } from '@inyon/protocol'
import { useStore } from '../lib/store.ts'
import { allPanes, paneHref, paneTitle, terminalName } from '../lib/overview.ts'
import { AgentLogo } from '../lib/skin.tsx'
import { MachineIcon, machineKindOf } from './ui/MachineIcon.tsx'
import { StateDot, shownState } from './ui/status.tsx'
import { machineMenu } from './menus.tsx'
import { contextMenu } from './ui/ContextMenu.tsx'
import { Logo } from './AppShell.tsx'

const iconClass = (active = false) => clsx('relative flex size-10 shrink-0 items-center justify-center rounded-xl transition-colors', active ? 'bg-elev text-fg shadow-card ring-1 ring-line' : 'text-fg-3 hover:bg-hover hover:text-fg')

/** A narrow desktop navigation rail. All sessions remain reachable, even in folded tree groups. */
export function SessionRail({ onExpand, onNew, onSearch }: { onExpand: () => void; onNew: () => void; onSearch: () => void }) {
  const hosts = useStore((s) => s.hosts)
  const mutedNative = useStore((s) => s.organize.mutedNativeHosts)
  const mutedHosts = useStore((s) => s.organize.mutedHosts)
  const nav = useNavigate()
  const loc = useLocation()
  return <aside aria-label="Collapsed sidebar" className="pt-safe hidden w-16 shrink-0 flex-col items-center border-r border-line bg-sidebar md:flex">
    <div className="flex h-[60px] shrink-0 items-center">
      <button type="button" aria-label="Expand sidebar" title="Inyon · Expand sidebar" onClick={onExpand} className={iconClass()}><Logo target /></button>
    </div>
    <button type="button" aria-label="Search sessions" title="Search sessions" onClick={onSearch} className={iconClass()}><Search className="size-4" /></button>
    <button type="button" aria-label="New session" title="New session" onClick={onNew} className={iconClass()}><Plus className="size-4" /></button>
    <NavLink to="/" end aria-label="Overview" title="Overview" className={({ isActive }) => iconClass(isActive)}><LayoutGrid className="size-4" /></NavLink>
    <nav aria-label="Computers and sessions" className="min-h-0 w-full flex-1 overflow-y-auto px-3 pb-3">
      {hosts.map((host) => <Fragment key={host.config.id}>
        <div className="mt-3 border-t border-line pt-2">
          <NavLink {...contextMenu(() => machineMenu(host, nav))} to={`/machines/${encodeURIComponent(host.config.id)}`} aria-label={host.config.name} title={`${host.config.name} · ${host.status}`} className={({ isActive }) => iconClass(isActive)}>
            <MachineIcon kind={machineKindOf(host)} size={20} />
            {mutedHosts?.includes(host.config.id) && <VolumeX className="absolute right-0 top-0 size-3 rounded bg-sidebar text-fg-3" aria-label="Machine muted" />}
            <span className={clsx('absolute right-1.5 bottom-1.5 size-1.5 rounded-full', host.status === 'online' ? 'bg-ok' : 'bg-fg-3')} />
          </NavLink>
        </div>
        {hasNative(host) && <Link to={`/m/${encodeURIComponent(host.config.id)}/native`} aria-label={`${host.config.name} · Native conversations`} {...contextMenu(() => nativeMenu(host.config.id))} title={`${host.config.name} · Native conversations`} className={iconClass(loc.pathname.startsWith(`/m/${encodeURIComponent(host.config.id)}/native`))}><NativeIcon size={20} />{mutedNative?.includes(host.config.id) && <VolumeX className="absolute right-0 top-0 size-3 rounded bg-sidebar text-fg-3" aria-label="Native conversations muted" />}</Link>}
        {allPanes([host]).map((r) => {
          const href = paneHref(host.config.id, r.pane.id)
          const label = `${host.config.name} · ${r.session.name}:${r.window.index} · ${r.pane.agent ? paneTitle(r) : terminalName(r) ?? r.pane.command}`
          return <Link key={r.pane.id} to={href} aria-label={label} title={label} className={iconClass(loc.pathname === href)}>
            <AgentLogo kind={r.pane.agent?.kind} size={20} active={!!r.pane.agent && isBusy(r.pane.agent)} />
            {r.pane.agent && <span className="absolute right-1 bottom-1"><StateDot state={shownState(r.pane.agent, host)} /></span>}
          </Link>
        })}
      </Fragment>)}
    </nav>
    <div className="space-y-1 border-t border-line py-3">
      <NavLink to="/machines" aria-label="Machines" title="Machines" className={({ isActive }) => iconClass(isActive)}><Monitor className="size-4" /></NavLink>
      <NavLink to="/pages" aria-label="Pages" title="Pages" className={({ isActive }) => iconClass(isActive)}><PanelsTopLeft className="size-4" /></NavLink>
      <NavLink to="/settings" aria-label="Settings" title="Settings" className={({ isActive }) => iconClass(isActive)}><Settings className="size-4" /></NavLink>
    </div>
  </aside>
}
