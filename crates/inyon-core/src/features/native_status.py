"""Read-only native Codex/AGY observers; executed after devin_status definitions.
No hooks, RPC control, terminal attachment, or writes to agent stores.
"""
import datetime
import fcntl
import re
import struct

HOME = Path.home()


def stamp(value):
    if isinstance(value, (int, float)):
        return int(value / 1000 if value > 100000000000 else value)
    try:
        return int(datetime.datetime.fromisoformat(str(value).replace('Z', '+00:00')).timestamp())
    except (ValueError, TypeError):
        return 0


def locked(path):
    """Query kernel lock ownership, never acquire/release another agent's lock."""
    try:
        with path.open('rb') as f:
            value = fcntl.fcntl(f, fcntl.F_GETLK, struct.pack('qqihh', 0, 0, 0, fcntl.F_WRLCK, 0))
        return struct.unpack('qqihh', value)[3] != fcntl.F_UNLCK
    except (OSError, ValueError, struct.error):
        return False


class Snapshot(sqlite3.Connection):
    def close(self):
        super().close()
        if getattr(self,'immutable_path',None):
            p, signature = self.immutable_path
            st=p.stat()
            if Path(str(p)+'-wal').exists() or (st.st_ino,st.st_size,st.st_mtime_ns)!=signature:
                raise sqlite3.OperationalError('native store changed during immutable read')


def readonly(path):
    # AGY sometimes uses exclusive rollback-journal mode. Do not create SHM or ignore WAL.
    wal = Path(str(path) + '-wal')
    immutable = not wal.exists()
    st=path.stat()
    db = sqlite3.connect(path.as_uri() + ('?mode=ro&immutable=1' if immutable else '?mode=ro'), uri=True, timeout=.1, factory=Snapshot)
    if immutable: db.immutable_path=(path,(st.st_ino,st.st_size,st.st_mtime_ns))
    db.execute('PRAGMA query_only=ON')
    deadline = time.monotonic() + .3
    db.set_progress_handler(lambda: int(time.monotonic() > deadline), 1000)
    return db


class Tail:
    def __init__(self):
        self.cache = {}

    def read(self, path):
        st = path.stat()
        old = self.cache.get(str(path))
        signature = (st.st_ino, st.st_size, st.st_mtime_ns)
        if old and old[0] == signature:
            return old[1]
        # Bound startup reads; live changes append to a small parsed tail.
        incremental = old and old[0][0] == st.st_ino and old[0][1] < st.st_size
        offset = old[0][1] if incremental else max(0, st.st_size - 262144)
        with path.open('rb') as f:
            f.seek(offset)
            raw = f.read(524288)
        if offset and not incremental:
            skipped, separator, raw = raw.partition(b'\n'); offset += len(skipped) + len(separator)
        complete, _, partial = raw.rpartition(b'\n')
        rows = list(old[1]) if incremental else []
        for line in complete.splitlines():
            try:
                row = json.loads(line)
                if isinstance(row, dict): rows.append(row)
            except (ValueError, TypeError): pass
        # Do not advance over a partially written line.
        end = offset + len(raw) - len(partial)
        rows = rows[-128:]
        self.cache[str(path)] = ((st.st_ino, end, st.st_mtime_ns), rows)
        if len(self.cache) > 512:
            self.cache.pop(next(iter(self.cache)))
        return rows


class CodexObserver:
    def __init__(self, root):
        self.root, self.tail = root, Tail()

    def read(self):
        state = self.root / 'state_5.sqlite'
        if not state.exists(): return []
        locks = {p.stem for p in (self.root / 'thread-writer-locks').glob('*.lock') if locked(p)}
        db = readonly(state)
        try:
            db.row_factory = sqlite3.Row
            rows = {r['id']: dict(r) for r in db.execute('SELECT id,title,rollout_path,updated_at,source FROM threads WHERE archived=0 ORDER BY updated_at DESC LIMIT 128')}
            for sid in locks - rows.keys():
                r = db.execute('SELECT id,title,rollout_path,updated_at,source FROM threads WHERE id=?', (sid,)).fetchone()
                if r: rows[sid] = dict(r)
        finally: db.close()
        hp = self.root / 'thread_history_1.sqlite'
        history = readonly(hp) if hp.exists() else None
        output = []
        try:
            for sid, r in rows.items():
                # Spawned agents aren't separate user conversations.
                if r['source'].startswith('{') or r['source']=='subagent': continue
                state, completion, body = 'unknown', None, None
                path = Path(r['rollout_path'])
                ids = [sid]
                suffix = re.search(r'_([0-9a-f-]{36})\.jsonl$', path.name)
                if suffix: ids.append(suffix[1])
                turn = None
                if history:
                    placeholders = ','.join('?' for _ in ids)
                    turn = history.execute(f'SELECT thread_id,turn_id,status,completed_at,final_agent_item_id FROM thread_turns WHERE thread_id IN ({placeholders}) ORDER BY started_at DESC LIMIT 1', ids).fetchone()
                if turn:
                    state = 'working' if turn[2] == 'inProgress' and sid in locks else 'idle' if turn[2] in ('completed', 'interrupted', 'failed') else 'unknown'
                    if turn[2] == 'completed':
                        completion = turn[1]
                        if turn[4]:
                            item = history.execute('SELECT item_json FROM thread_items WHERE thread_id=? AND turn_id=? AND item_id=?', (turn[0],turn[1],turn[4])).fetchone()
                            if item: body = obj(item[0]).get('text', '')
                else:
                    # Older builds store explicit turn lifecycle only in rollouts.
                    try: records = self.tail.read(path)
                    except OSError: records = []
                    for record in records:
                        if record.get('type') != 'event_msg': continue
                        event = record.get('payload') or {}; kind = event.get('type')
                        if kind == 'task_started': state, completion = ('working' if sid in locks else 'unknown'), None
                        elif kind == 'task_complete':
                            state, completion, body = 'idle', (None if event.get('error') else event.get('turn_id') or record.get('timestamp')), event.get('last_agent_message')
                        elif kind == 'turn_aborted': state, completion = 'idle', None
                output.append(dict(id=sid,agent='codex',source=r['source'],title=r['title'][:160],state=state,updated=(stamp(turn[3]) if turn and completion and turn[3] else r['updated_at']),pane=None,completion=completion,body=' '.join(str(body or '').split())[:240]))
        finally:
            if history: history.close()
        return output


class AgyObserver:
    def __init__(self, root):
        self.root, self.tail = root, Tail()

    def read(self):
        p = self.root / 'conversation_summaries.db'
        if not p.exists(): return []
        db = readonly(p)
        try:
            columns = 'conversation_id,title,preview,status,not_fully_idle,killed,last_modified_time,parent_conversation_id'
            rows = db.execute('SELECT '+columns+' FROM conversation_summaries ORDER BY last_modified_time DESC LIMIT 128').fetchall()
            known = {r[0] for r in rows}
            for lock in (self.root/'presence').glob('*.lock'):
                if lock.stem not in known and locked(lock):
                    row = db.execute('SELECT '+columns+' FROM conversation_summaries WHERE conversation_id=?',(lock.stem,)).fetchone()
                    if row: rows.append(row)
        finally: db.close()
        output = []
        for sid, title, preview, status, background, killed, updated, parent in rows:
            if parent: continue
            alive = locked(self.root / 'presence' / (sid + '.lock'))
            busy = status not in ('', 'CASCADE_RUN_STATUS_IDLE') or bool(background)
            state = 'working' if busy and alive and not killed else 'unknown' if busy else 'idle'
            completion, body = None, preview
            if not busy and not killed:
                path = self.root / 'brain' / sid / '.system_generated/logs/transcript_full.jsonl'
                try: records = self.tail.read(path)
                except OSError: records = []
                for record in reversed(records):
                    kind = record.get('type')
                    if kind == 'USER_INPUT' or (kind == 'SYSTEM_MESSAGE' and '[Message] timestamp=' in record.get('content','')):
                        # A newly queued user/background message must not reuse the previous reply's completion.
                        state = 'working' if alive else 'unknown'
                        break
                    if kind in ('CANCELED','ERROR'): break
                    if kind == 'PLANNER_RESPONSE':
                        if record.get('status') == 'DONE' and not record.get('tool_calls') and record.get('content','').strip():
                            completion = f"{record.get('step_index')}:{record.get('created_at')}"
                            body = record['content']
                        break
            output.append(dict(id=sid,agent='antigravity',title=title[:160],state=state,updated=stamp(updated),pane=None,completion=completion,body=' '.join(str(body or '').split())[:240]))
        return output


def native_watch():
    # One transport for all stores. Exceptions in one source do not erase other agents.
    observers = [('codex',CodexObserver(HOME/'.codex')),('agy-app',AgyObserver(HOME/'.gemini/antigravity')),('agy-cli',AgyObserver(HOME/'.gemini/antigravity-cli'))]
    devin, identity, cached, previous, heartbeat = None, None, {}, None, 0
    while True:
        try:
            path = DATA/'sessions.db';st = path.stat() if path.exists() else None
            current = (st.st_dev,st.st_ino) if st else None
            if identity != current:
                if devin: devin.close()
                devin = Observer(path) if current else None;identity = current
            if devin:
                owners, panes = processes()
                cached['devin'] = [dict(r,agent='devin') for r in devin.read(owners,panes)]
        except (OSError,ValueError,sqlite3.Error,subprocess.SubprocessError):
            # Unavailable != completed. Unknown clears live count but keeps completion token baseline.
            cached['devin'] = [dict(r,state='unknown',completion=None) for r in cached.get('devin',[])]
            if devin: devin.close()
            devin,identity=None,None
        for name, observer in observers:
            try: cached[name] = observer.read()
            except (OSError,ValueError,sqlite3.Error):
                cached[name] = [dict(r,state='unknown',completion=None) for r in cached.get(name,[])]
        merged = {}
        for group in cached.values():
            for row in group:
                key = (row['agent'],row['id']);old = merged.get(key)
                # App and CLI indexes can contain mirrored IDs. Prefer current live owner, then latest record.
                if not old or (row['state']=='working',row['updated'],bool(row['completion'])) > (old['state']=='working',old['updated'],bool(old['completion'])):
                    merged[key] = row
        rows = sorted(merged.values(),key=lambda r:r['updated'],reverse=True)
        active = [r for r in rows if r['state']=='working']
        rows = active + [r for r in rows if r['state']!='working'][:40]
        value = dict(available=True,sessions=rows)
        if value != previous:
            if previous is None:
                emit(value)
            else:
                old = {(r['agent'],r['id']):r for r in previous['sessions']}
                new = {(r['agent'],r['id']):r for r in rows}
                emit(dict(available=True, updates=[r for k,r in new.items() if old.get(k)!=r], removed=[list(k) for k in old if k not in new]))
            previous=value;heartbeat=time.monotonic()
        elif time.monotonic()-heartbeat >= 30:
            emit({'heartbeat':True});heartbeat=time.monotonic()
        ready,_,_ = select.select([sys.stdin],[],[],2 if active else 5)
        if ready and not os.read(sys.stdin.fileno(),4096): break
    if devin: devin.close()


if __name__ == '__main__':
    native_watch()
