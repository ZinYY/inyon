"""Index Claude's current parent-UUID chain without copying conversation content."""
import json
import hashlib
import re
import sys
from collections import OrderedDict
from datetime import datetime, timezone
from pathlib import Path


def prompt_text(value):
    if not isinstance(value, str):
        return ''
    # Claude's paste wrapper is transport markup; the body is the exact input.
    return re.sub(r'</?pasted_content\b[^>]*>', '', value).strip()


def prompt_key(value):
    return ' '.join(prompt_text(value).split())


def timestamp_ms(value):
    try:
        return int(datetime.fromisoformat(value.replace('Z', '+00:00')).timestamp() * 1000)
    except (ValueError, TypeError, AttributeError, OverflowError):
        return None


class RequestHistory:
    """Small, text-only projection of Claude's native keep/tail request snapshots."""
    def __init__(self):
        self.blobs = OrderedDict()
        self.bytes = 0
        self.refs = []
        self.session = None

    def apply(self, row):
        session = row.get('sessionId')
        if not isinstance(session, str):
            return None
        if row.get('type') == 'api-request-blob':
            key, message = row.get('hash'), row.get('message')
            if not isinstance(key, str) or not isinstance(message, dict):
                return None
            content = message.get('content')
            blocks = content if isinstance(content, list) else []
            texts = [b['text'] for b in blocks if isinstance(b, dict) and b.get('type') == 'text' and isinstance(b.get('text'), str)]
            text = content if isinstance(content, str) else '\n\n'.join(texts)
            if len(text) > 200000:
                return None
            projection = {'session': session, 'role': message.get('role'), 'text': text,
                          'results': [b.get('tool_use_id') for b in blocks if isinstance(b, dict) and b.get('type') == 'tool_result'],
                          'calls': any(isinstance(b, dict) and b.get('type') == 'tool_use' for b in blocks)}
            old = self.blobs.pop(key, None)
            self.bytes -= len(old['text']) if old else 0
            self.blobs[key] = projection
            self.bytes += len(text)
            while len(self.blobs) > 2048 or self.bytes > 4 * 1024 * 1024:
                self.bytes -= len(self.blobs.popitem(last=False)[1]['text'])
            return None
        if row.get('type') != 'api-request':
            return None
        keep, tail = row.get('keep'), row.get('tail')
        if session != self.session:
            self.refs, self.session = [], session
        if type(keep) is not int or keep < 0 or keep > len(self.refs) or not isinstance(tail, list) or keep + len(tail) > 4096 or not all(isinstance(h, str) for h in tail):
            self.refs = []
            return None
        self.refs = self.refs[:keep] + tail
        if len(self.refs) < 3:
            return None
        triple = [self.blobs.get(h) for h in self.refs[-3:]]
        if any(not b or b['session'] != session for b in triple):
            return None
        previous, answer, prompt = triple
        if previous['role'] != 'user' or not previous['results'] or not all(isinstance(i, str) for i in previous['results']):
            return None
        if answer['role'] != 'assistant' or answer['calls'] or answer['results'] or not answer['text'].strip():
            return None
        if prompt['role'] != 'user' or prompt['results'] or not prompt['text'].strip():
            return None
        return previous, answer, prompt


def index(lines, before=None, since=0, windows_psmux=False, history=()):
    parents = {}
    snapshots, session_ids, directories = [], set(), {}
    tool_gaps = {}
    completion_ids, native_sessions, human_texts = set(), {}, {}
    completion_replies, conflicting, completion_checked = {}, set(), set()
    requests, last_human = RequestHistory(), None
    assistant_groups, result_calls, calls = {}, {}, {}
    leaf = None
    size = 0
    new_turn = False
    kinds, times, human, last_prompts, prompt_bodies = {}, {}, set(), [], {}
    for raw in lines:
        offset = size
        size += len(raw)
        try:
            row = json.loads(raw)
        except (ValueError, UnicodeError):
            continue
        if windows_psmux:
            triple = requests.apply(row)
            if row.get('type') == 'api-request' and last_human:
                session = row.get('sessionId')
                requested, submitted = timestamp_ms(row.get('timestamp')), timestamp_ms(times.get(last_human))
                # Both sides of the missing answer must have native identity:
                # the next prompt's parent chain names this exact completion,
                # and the preceding tool result names the exact API tool call.
                at, seen = parents.get(last_human), set()
                while at in completion_ids and at not in seen and parents.get(at) in parents:
                    seen.add(at)
                    at = parents[at]
                gap = tool_gaps.get(at) if at in completion_ids else None
                completed = timestamp_ms(times.get(at))
                eligible = gap and requested is not None and submitted is not None and completed is not None and completed <= submitted and 0 <= requested - submitted <= 120000
                if eligible:
                    completion_checked.add(at)
                if triple and eligible:
                    previous, answer, prompt = triple
                    missing, prior = gap
                    ids = result_calls.get(prior, [])
                    if (missing not in parents and ids and set(ids) == set(previous['results'])
                            and all(native_sessions.get(u) == session for u in (at, prior, last_human))
                            and prompt_text(human_texts.get(last_human)) == prompt_text(prompt['text'])):
                        record = {'type': 'assistant', 'uuid': missing, 'parentUuid': prior,
                                  'timestamp': times.get(at, ''), 'message': {'id': missing, 'role': 'assistant',
                                  'content': [{'type': 'text', 'text': answer['text']}]}}
                        if at in completion_replies and completion_replies[at] != record:
                            conflicting.add(at)
                        completion_replies[at] = record
            if isinstance(row.get('sessionId'), str):
                session_ids.add(row['sessionId'])
            if row.get('type') == 'file-history-snapshot' and not row.get('isSnapshotUpdate'):
                snap = row.get('snapshot') or {}
                stamp = timestamp_ms(snap.get('timestamp'))
                if isinstance(row.get('messageId'), str) and stamp is not None:
                    snapshots.append((row['messageId'], stamp))
            if row.get('type') == 'last-prompt' and isinstance(row.get('lastPrompt'), str):
                prompt = row['lastPrompt']
                last_prompts.append((row.get('leafUuid'), prompt, prompt_bodies.get(prompt_key(prompt), prompt)))
            # Some Windows releases omit the user row entirely, but preserve the
            # exact pasted text in an API snapshot and last-prompt's leaf link.
            # Retain text only, never document/image payloads or system context.
            if row.get('type') == 'api-request-blob' and row.get('message', {}).get('role') == 'user':
                blocks = row['message'].get('content')
                for block in blocks if isinstance(blocks, list) else []:
                    text = block.get('text') if isinstance(block, dict) and block.get('type') == 'text' else None
                    if isinstance(text, str) and len(text) <= 200000 and not text.lstrip().startswith(('<system-', '<local-command-', '<command-')):
                        prompt_bodies[prompt_key(text)] = prompt_text(text)
        uid = row.get('uuid')
        if not isinstance(uid, str) or 'parentUuid' not in row or row.get('isSidechain'):
            continue
        content = row.get('message', {}).get('content')
        if row.get('type') == 'assistant':
            group = row.get('message', {}).get('id')
            if isinstance(group, str):
                assistant_groups.setdefault(group, set()).add(uid)
            for block in content if isinstance(content, list) else []:
                if isinstance(block, dict) and block.get('type') == 'tool_use':
                    calls[block.get('id')] = uid
        elif row.get('type') == 'user':
            result_calls[uid] = [b.get('tool_use_id') for b in content if isinstance(b, dict) and b.get('type') == 'tool_result'] if isinstance(content, list) else []
        native_sessions[uid] = row.get('sessionId')
        kinds[uid] = row.get('type')
        times[uid] = row.get('timestamp', '')
        directories[uid] = row.get('cwd')
        if row.get('type') == 'user' and not row.get('isMeta'):
            if isinstance(content, str) and not content.lstrip().startswith(('<command-', '<local-command-')):
                human.add(uid)
            elif isinstance(content, list) and content and all(isinstance(b, dict) and b.get('type') != 'tool_result' for b in content):
                human.add(uid)
        if uid in human:
            blocks = content if isinstance(content, list) else []
            human_texts[uid] = content if isinstance(content, str) else '\n\n'.join(b['text'] for b in blocks if isinstance(b, dict) and b.get('type') == 'text' and isinstance(b.get('text'), str))
            last_human = uid
        if before and offset >= since and row.get('type') == 'user' and not row.get('isMeta'):
            if isinstance(content, str) and not content.lstrip().startswith('<command-'):
                new_turn = True
            elif isinstance(content, list) and content and all(b.get('type') != 'tool_result' for b in content):
                new_turn = True
        parent = row.get('parentUuid')
        # Windows can omit runtime/user records after resume as well as between
        # tool results. A dangling assistant parent does not prove a rewind.
        # Keep the preceding verified segment as history, without inventing the
        # missing input. Explicit roots, human turns and known rewind parents
        # never use this fallback. Resolve forward references after the scan.
        completion = row.get('type') == 'system' and row.get('subtype') in ('stop_hook_summary', 'turn_duration')
        if completion:
            completion_ids.add(uid)
        # Completion metadata can reference a final response that Windows never
        # persisted. It must not cut off the preceding verified conversation.
        # Repeated snapshots of one UUID keep their first continuity edge;
        # overwriting it with the previous leaf can create a self-loop.
        if windows_psmux and (row.get('type') == 'assistant' or completion) and isinstance(parent, str) and leaf and uid not in parents:
            tool_gaps[uid] = (parent, leaf)
        # Compaction starts a new context, but its earlier conversation is still history.
        if row.get('subtype') == 'compact_boundary' and parent is None:
            # The logical parent can be an attachment that Claude never persisted.
            # Its preserved segment names the last actual message on the active
            # branch, including when compaction follows a rewind.
            metadata = row.get('compactMetadata') or {}
            segment = metadata.get('preservedSegment') or {}
            preserved = metadata.get('preservedMessages') or {}
            candidates = [row.get('logicalParentUuid'), segment.get('tailUuid'),
                          *reversed(preserved.get('allUuids') or []), leaf]
            parent = next((p for p in candidates if isinstance(p, str) and p in parents), None)
        if uid not in parents:
            parents[uid] = parent if isinstance(parent, str) else None
        leaf = uid
    gaps = {uid: previous for uid, (parent, previous) in tool_gaps.items() if parent not in parents}
    if before in parents and not new_turn:
        leaf = parents[before]
    active = set()
    # Parallel tool results point at their own call, not necessarily the previous
    # physical record. Keep siblings of an active assistant message and their
    # results; a linear parent walk otherwise silently drops completed tools.
    related = {}
    for group in assistant_groups.values():
        for uid in group:
            related.setdefault(uid, set()).update(group - {uid})
    for uid, ids in result_calls.items():
        for call in ids:
            if call in calls:
                related.setdefault(calls[call], set()).add(uid)
    pending = [leaf]
    while pending:
        at = pending.pop()
        if at not in parents or at in active:
            continue
        active.add(at)
        pending.append(parents[at])
        if at in gaps:
            pending.append(gaps[at])
        pending.extend(related.get(at, ()))
    prefixes, ambiguous = {}, set()
    if windows_psmux:
        for tip, prompt, text in last_prompts:
            if not isinstance(tip, str):
                continue
            at, seen, first_assistant = tip, set(), None
            while at in parents and at not in seen and at not in human:
                seen.add(at)
                if kinds.get(at) == 'assistant':
                    first_assistant = at
                at = parents[at]
            # A linked turn with an absent parent, not an explicit root or a
            # rewind. Never create a second prompt for a persisted human turn.
            if at in human or not isinstance(at, str) or at in parents or first_assistant not in active or not prompt.strip():
                continue
            recovered = {'type': 'user', 'uuid': at, 'timestamp': times.get(first_assistant, ''),
                         'message': {'role': 'user', 'content': text}}
            if first_assistant in prefixes and prompt_key(prefixes[first_assistant]['message']['content']) != prompt_key(text):
                ambiguous.add(first_assistant)
            prefixes[first_assistant] = recovered
        for uid in ambiguous:
            prefixes.pop(uid, None)
        # A few Windows builds omit both the user row and its last-prompt
        # receipt. Recover only from native input history with an exact session,
        # folder and a near-simultaneous input snapshot. A dangling parent alone
        # is not enough. Do not infer text from model output or another session.
        candidates = {}
        if len(session_ids) == 1:
            for uid in active:
                if uid in prefixes or uid in ambiguous or kinds.get(uid) != 'assistant':
                    continue
                parent = parents[uid]
                stamp = timestamp_ms(times.get(uid))
                if not isinstance(parent, str) or parent in parents or stamp is None:
                    continue
                previous = tool_gaps.get(uid, (None, None))[1]
                prior_stamp = timestamp_ms(times.get(previous))
                matches = [(mid, at) for mid, at in snapshots if mid not in parents
                           and 0 <= stamp - at <= 120000
                           and (prior_stamp is None or prior_stamp < at)]
                if len(matches) == 1 and isinstance(directories.get(uid), str):
                    candidates[uid] = matches[0]
        if candidates:
            receipts = []
            for raw in history:
                try:
                    row = json.loads(raw) if not isinstance(raw, dict) else raw
                except (ValueError, UnicodeError):
                    continue
                if isinstance(row, dict) and row.get('sessionId') in session_ids:
                    receipts.append(row)
            for uid, (mid, stamp) in candidates.items():
                matches = []
                for row in receipts:
                    at, text, folder = row.get('timestamp'), row.get('display'), row.get('project')
                    if not isinstance(at, (int, float)) or not abs(at - stamp) <= 1000:
                        continue
                    if not isinstance(folder, str) or folder.replace('\\', '/').casefold() != directories[uid].replace('\\', '/').casefold():
                        continue
                    if not isinstance(text, str) or not text.strip() or len(text) > 200000:
                        continue
                    if text.lstrip().startswith(('/', '!', '<')) or re.search(r'\[Pasted (?:text|image)', text):
                        continue
                    matches.append((at, text))
                # Duplicate receipts are harmless; competing inputs are not.
                matches = list(dict.fromkeys(matches))
                if len(matches) == 1 and sum(v == (mid, stamp) for v in candidates.values()) == 1:
                    prefixes[uid] = {'type': 'user', 'uuid': mid,
                                     'timestamp': datetime.fromtimestamp(matches[0][0] / 1000, timezone.utc).isoformat().replace('+00:00', 'Z'),
                                     'message': {'role': 'user', 'content': matches[0][1]}}
    # Recovered text belongs immediately before its verified completion marker,
    # never at the later request's physical file position. A native row wins if
    # it arrives late; a rewind excludes the completion and its recovered text.
    for uid, record in completion_replies.items():
        if uid in active and uid not in conflicting and record['uuid'] not in parents:
            prefixes[uid] = record
    completion_pending = windows_psmux and any(uid in active and uid in gaps and uid not in prefixes and uid not in completion_checked for uid in completion_ids)
    discarded = sorted(set(parents) - active)
    signature = hashlib.sha256(json.dumps([discarded, sorted((k, v) for k, v in gaps.items() if k in active), prefixes], sort_keys=True, separators=(',', ':')).encode()).hexdigest()
    return {'known': list(active), 'discarded': discarded, 'leaf': leaf, 'size': size, 'signature': signature,
            'bridged': bool(gaps), 'prefixes': prefixes, 'repair_enabled': windows_psmux,
            'completion_pending': completion_pending,
            'repair_pending': windows_psmux and any(kinds.get(uid) == 'assistant' and isinstance(parents[uid], str)
                and parents[uid] not in parents and uid not in prefixes for uid in active)}


if __name__ == '__main__':
    windows_psmux = '--windows-psmux' in sys.argv
    sys.argv = [arg for arg in sys.argv if arg != '--windows-psmux']
    with open(sys.argv[1], 'rb') as stream:
        before = sys.argv[2] if len(sys.argv) > 2 else None
        since = int(sys.argv[3]) if len(sys.argv) > 3 else 0
        def history_lines():
            # Standard and custom CLAUDE_CONFIG_DIR both keep projects beside
            # history.jsonl. Read it locally only when a verified gap needs it.
            path = Path(sys.argv[1])
            if path.parent.parent.name != 'projects':
                return
            try:
                with (path.parent.parent.parent / 'history.jsonl').open('rb') as history:
                    yield from history
            except OSError:
                return
        print(json.dumps(index(stream, before, since, windows_psmux, history_lines()), separators=(',', ':')))
