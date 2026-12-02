"""Passive Devin status observer. Never resumes, locks, writes or signals an agent."""
import json
import os
from pathlib import Path
import select
import sqlite3
import subprocess
import sys
import time

DATA = Path(os.environ.get('DEVIN_SESSIONS_DIR') or Path(os.environ.get('XDG_DATA_HOME', str(Path.home() / '.local/share'))) / 'devin/cli')


def processes():
    raw = subprocess.run(['ps', '-axo', 'pid=,ppid=,comm='], capture_output=True, text=True, timeout=2)
    if raw.returncode:
        raise OSError('process snapshot unavailable')
    parents, agents = {}, set()
    for line in raw.stdout.splitlines():
        fields = line.strip().split(None, 2)
        if len(fields) == 3:
            pid, parent = map(int, fields[:2])
            parents[pid] = parent
            if Path(fields[2]).name == 'devin':
                agents.add(pid)
    owners = {}
    for path in (DATA / 'session_locks').glob('*.lock'):
        try:
            pid = int(path.read_text().strip())
            if pid in agents:
                owners[path.stem] = pid
        except (OSError, ValueError):
            pass
    panes = {}
    if owners:
        try:
            # Read pane identities only: no attach, control client or terminal output.
            env = dict(os.environ)
            env['PATH'] = '/opt/homebrew/bin:/usr/local/bin:' + env.get('PATH', '')
            result = subprocess.run(['tmux', 'list-panes', '-a', '-F', '#{pane_id}\t#{pane_pid}'], capture_output=True, text=True, timeout=2, env=env)
            roots = {int(pid): pane for pane, pid in (line.split('\t') for line in result.stdout.splitlines())}
            for sid, pid in owners.items():
                visited = set()
                while pid > 1 and pid not in visited:
                    if pid in roots:
                        panes[sid] = roots[pid]
                        break
                    visited.add(pid)
                    pid = parents.get(pid, 0)
        except (OSError, ValueError, subprocess.SubprocessError):
            pass
    return owners, panes


def obj(raw):
    value = json.loads(raw or '{}')
    return value if isinstance(value, dict) else {}


def classify(db, sid, head, alive):
    """Follow the selected branch only; quiet time and process exit are not completion."""
    visited = set()
    while head is not None and head not in visited and len(visited) < 128:
        visited.add(head)
        row = db.execute('SELECT parent_node_id,chat_message FROM message_nodes WHERE session_id=? AND node_id=?', (sid, head)).fetchone()
        if not row:
            return 'unknown', None, None
        msg = obj(row[1]); role = msg.get('role'); meta = msg.get('metadata') or {}
        telemetry = meta.get('telemetry') or {}
        if role == 'system' and isinstance(telemetry, dict) and telemetry.get('source') == 'response_interrupted':
            # A shared Desktop Agent stays alive after cancelling one session.
            # This native marker ends that turn, without a successful completion
            # token. Never walk past it and revive the preceding user request.
            return 'idle', None, None
        if role == 'assistant':
            if meta.get('finish_reason') in ('stop', 'end_turn') and not msg.get('tool_calls'):
                content = msg.get('content') or []
                text = content if isinstance(content, str) else '\n'.join(p.get('text', '') for p in content if isinstance(p, dict) and p.get('type') == 'text')
                # Copies/compaction retain message identity; unrelated new heads aren't new turns.
                identity = msg.get('message_id')
                return 'idle', str(identity) if identity else None, ' '.join(text.split())[:240]
            return ('working' if alive else 'unknown'), None, None
        if role == 'tool' or (role == 'user' and meta.get('is_user_input') is True):
            return ('working' if alive else 'unknown'), None, None
        head = row[0]
    return 'unknown', None, None


class Observer:
    def __init__(self, path):
        self.db = sqlite3.connect(path.as_uri() + '?mode=ro', uri=True, timeout=.15)
        self.db.execute('PRAGMA query_only=ON')
        self.version = None
        self.cached = {}
        self.owners = None
        self.panes = None

    def read(self, owners, panes):
        version = self.db.execute('PRAGMA data_version').fetchone()[0]
        if version == self.version and owners == self.owners and panes == self.panes:
            return list(self.cached.values())
        deadline = time.monotonic() + .5
        self.db.set_progress_handler(lambda: int(time.monotonic() > deadline), 1000)
        self.db.execute('BEGIN')
        try:
            # Bounded discovery plus every live owner, even if its session is old.
            rows = dict((r[0], r) for r in self.db.execute('SELECT id,title,main_chain_id,last_activity_at FROM sessions WHERE hidden=0 ORDER BY last_activity_at DESC LIMIT 512'))
            for sid in owners:
                if sid not in rows:
                    r = self.db.execute('SELECT id,title,main_chain_id,last_activity_at FROM sessions WHERE id=? AND hidden=0', (sid,)).fetchone()
                    if r:
                        rows[sid] = r
            result = {}
            for sid, title, head, updated in rows.values():
                state, completion, body = classify(self.db, sid, head, sid in owners)
                result[sid] = dict(id=sid, updated=updated, title=(title or sid)[:160], state=state, pane=panes.get(sid), completion=completion, body=body)
            self.cached, self.version, self.owners, self.panes = result, version, owners, panes
            return list(result.values())
        finally:
            self.db.rollback()
            self.db.set_progress_handler(None, 0)

    def close(self):
        self.db.close()


def emit(value):
    print(json.dumps(value, ensure_ascii=False, separators=(',', ':')), flush=True)


def watch():
    reader, identity, previous, heartbeat = None, None, None, 0
    while True:
        delay = 5
        try:
            path = DATA / 'sessions.db'
            st = path.stat() if path.exists() else None
            current = (st.st_dev, st.st_ino) if st else None
            if current != identity:
                if reader:
                    reader.close()
                reader = Observer(path) if current else None
                identity = current
            if reader:
                owners, panes = processes()
                sessions = reader.read(owners, panes)
                value = {'available': True, 'sessions': sessions}
                delay = 2 if owners else 10
            else:
                value = {'available': False, 'sessions': []}
                delay = 30
        except (OSError, ValueError, sqlite3.Error, subprocess.SubprocessError):
            value = {'error': 'Devin status temporarily unavailable'}
            if reader:
                reader.close()
            reader, identity = None, None
        if value != previous:
            emit(value); previous = value; heartbeat = time.monotonic()
        elif time.monotonic() - heartbeat >= 30:
            emit({'heartbeat': True}); heartbeat = time.monotonic()
        # EOF cancels a silent observer immediately when its owning SSH channel is gone.
        ready, _, _ = select.select([sys.stdin], [], [], delay)
        if ready and not os.read(sys.stdin.fileno(), 4096):
            break
    if reader:
        reader.close()


if __name__ == '__main__':
    watch()
