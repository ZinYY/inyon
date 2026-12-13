import { Link, useParams } from 'react-router-dom'
import { ArrowLeft, MoreHorizontal, Volume2, VolumeX } from 'lucide-react'
import type { HostState, NativeActivity } from '@inyon/protocol'
import { useStore, toast } from '../lib/store.ts'
import { api } from '../lib/api.ts'
import { AgentLogo } from '../lib/skin.tsx'
import { StatePill } from './ui/status.tsx'
import { contextMenu, openContextMenu } from './ui/ContextMenu.tsx'

export const NATIVE_MESSAGE = 'This is a native conversation. Please operate directly on that computer.'
export const nativeHint = () => toast({ title: 'Native conversation', body: NATIVE_MESSAGE, tone: 'info' })
export const hasNative = (h: HostState) => /darwin|mac/i.test(h.os ?? '') || h.agents.includes('devin')
export function NativeIcon({ size = 20 }: { size?: number }) {
  return <span aria-hidden="true" style={{ width: size, height: size, display: 'inline-block', backgroundColor: 'currentColor', mask: 'url(/native-apple.webp) center / contain no-repeat', WebkitMask: 'url(/native-apple.webp) center / contain no-repeat' }} />
}
export function nativeMenu(host: string) {
  const muted = useStore.getState().organize.mutedNativeHosts?.includes(host) ?? false
  return [{ key: 'native-mute', label: muted ? 'Unmute' : 'Mute', icon: muted ? <Volume2 size={16} /> : <VolumeX size={16} />, onSelect: () => { void api.muteNative(host, !muted).catch((e) => toast({ title: 'Could not change mute', body: e.message, tone: 'error' })) } }]
}
export function NativeMenuButton({ host }: { host: string }) {
  return <button aria-label="Native conversations menu" className="rounded-lg p-1.5 text-fg-3 hover:bg-hover" onClick={(e) => { e.stopPropagation(); e.preventDefault(); const r = e.currentTarget.getBoundingClientRect(); openContextMenu({ x: r.right, y: r.bottom }, nativeMenu(host)) }}><MoreHorizontal size={18} /></button>
}
export function NativeLibraryCard({ host }: { host: HostState }) {
  const activity = useStore((s) => s.devin[host.config.id])
  const connected = useStore((s) => s.connected)
  const muted = useStore((s) => !!s.organize.mutedNativeHosts?.includes(host.config.id))
  const ready = connected && host.status === 'online' && activity?.online
  const working = ready ? activity.sessions.filter((s) => s.state === 'working').length : 0
  return <div className="relative rounded-3xl border border-line bg-elev shadow-card hover:border-line-strong" {...contextMenu(() => nativeMenu(host.config.id))}>
    <Link to={`/m/${encodeURIComponent(host.config.id)}/native`} className="flex flex-col gap-3 p-4 sm:gap-4 sm:p-5">
      <div className="flex items-center gap-2.5 pr-10"><NativeIcon size={26} /><span className="flex-1 text-xs text-fg-3">Native</span>{muted && <VolumeX size={14} aria-label="Native conversations muted" />}{ready ? <StatePill state={working ? 'working' : 'idle'} /> : host.status !== 'online' ? <StatePill state="offline" /> : <span className="text-xs text-fg-3">{!connected || !activity ? 'Checking…' : 'Status unavailable'}</span>}</div>
      <div><div className="text-[17px] font-semibold tracking-[-0.03em]">Native conversations</div><div className="mt-1 truncate font-mono text-xs text-fg-3">{host.config.name}</div></div>
      <p className="text-[13.5px] text-fg-2">{working ? `${working} working` : 'No active native conversations'}</p>
    </Link><div className="absolute right-3 top-3"><NativeMenuButton host={host.config.id} /></div>
  </div>
}
const label = (s: NativeActivity) => s.agent === 'codex' ? 'Codex' : s.agent === 'antigravity' ? 'AGY' : 'Devin'
export function NativeConversations() {
  const host = decodeURIComponent(useParams().host!)
  const machine = useStore((s) => s.hosts.find((h) => h.config.id === host))
  const snapshot = useStore((s) => s.devin[host])
  const connected = useStore((s) => s.connected)
  const muted = useStore((s) => !!s.organize.mutedNativeHosts?.includes(host))
  const ready = connected && machine?.status === 'online' && snapshot?.online
  const active = ready ? snapshot.sessions.filter((s) => s.state === 'working' || s.state === 'waiting') : []
  const history = snapshot?.history?.slice(0, 30) ?? []
  return <div className="min-h-0 flex-1 overflow-auto p-4 sm:p-6">
    <div className="mx-auto max-w-[1200px] space-y-5">
      <Link to="/" className="inline-flex items-center gap-2 text-sm text-fg-2"><ArrowLeft size={16} /> Overview</Link>
      <div className="flex items-center gap-3" {...contextMenu(() => nativeMenu(host))}><NativeIcon size={28} /><div className="flex-1"><h1 className="text-xl font-semibold">Native conversations</h1><p className="text-sm text-fg-2">{machine?.config.name ?? host}</p></div>{muted && <VolumeX size={18} aria-label="Native conversations muted" />}<NativeMenuButton host={host} /></div>
      {!ready && <p className="text-sm text-fg-3">{machine?.status !== 'online' || !connected ? 'Machine offline. Active status will refresh when it reconnects.' : 'Checking native conversations…'}</p>}
      {ready && !active.length && <p className="text-sm text-fg-3">No active native conversations.</p>}
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-3">{active.map((s) => <button key={`${s.agent}:${s.id}`} onClick={nativeHint} className="flex flex-col gap-4 rounded-3xl border border-line bg-elev p-5 text-left shadow-card hover:border-line-strong">
        <div className="flex items-center gap-2.5"><AgentLogo kind={s.agent ?? 'devin'} size={26} active /><span className="flex-1 text-sm font-medium">{label(s)}</span><StatePill state={s.state} /></div>
        <div className="line-clamp-2 text-[17px] font-semibold">{s.title || label(s)}</div><p className="line-clamp-3 text-sm text-fg-2">{s.body}</p>
      </button>)}</div>
      <h2 className="text-sm font-semibold text-fg-2">Previous Conversations</h2>
      <div className="divide-y divide-line overflow-hidden rounded-2xl border border-line">{history.map((s) => <button key={`${s.agent}:${s.id}:${s.completion}`} onClick={nativeHint} className="block w-full px-4 py-3 text-left hover:bg-hover">
        <div className="flex items-center gap-2 text-sm"><AgentLogo kind={s.agent ?? 'devin'} size={16} /><span className="font-medium">{label(s)}</span><span className="text-fg-3">Finished</span><time className="ml-auto text-xs tabular-nums text-fg-3" title={new Date(s.updated * 1000).toLocaleString()}>{new Date(s.updated * 1000).toLocaleTimeString()}</time></div>
        <div className="mt-1 truncate text-sm font-medium">{s.title}</div><p className="mt-0.5 line-clamp-2 text-xs text-fg-2">{s.body}</p>
      </button>)}</div>
      {!history.length && <p className="text-sm text-fg-3">Completed conversations will appear here. Up to 30 notifications are kept.</p>}
    </div>
  </div>
}
