"""Bounded, read-only naming projection; never transfer tool results or diagnostics."""
import json
import re
import sys

LIMIT = 262144


def project(raw, include_prompt=True, session=None):
    prompt = False
    for line in raw.splitlines():
        try:
            e = json.loads(line)
        except (ValueError, UnicodeError):
            continue
        if not isinstance(e, dict) or e.get('isSidechain'):
            continue
        if session is not None and isinstance(e.get('sessionId'), str) and e['sessionId'] != session:
            continue
        kind = e.get('type')
        row = {'type': kind}
        if isinstance(e.get('sessionId'), str):
            row['sessionId'] = e['sessionId']
        if kind in ('custom-title', 'ai-title'):
            key = 'customTitle' if kind == 'custom-title' else 'aiTitle'
            if not isinstance(e.get(key), str):
                continue
            row[key] = e[key][:500]
        elif kind == 'derived-from':
            row['sessions'] = [{k: x[k] for k in ('type', 'via') if k in x}
                               for x in e.get('sessions', []) if isinstance(x, dict)][:16]
        elif kind == 'user' and not e.get('isMeta'):
            c = e.get('message', {}).get('content')
            if isinstance(c, list):
                if any(isinstance(b, dict) and b.get('type') == 'tool_result' for b in c):
                    continue
                c = '\n'.join(b['text'] for b in c if isinstance(b, dict)
                              and b.get('type') == 'text' and isinstance(b.get('text'), str))
            if not isinstance(c, str):
                continue
            if c.lstrip().startswith('<command-name>/rename</command-name>'):
                match = re.search(r'<command-args>(.*?)</command-args>', c, re.S)
                if not match or not match[1].strip():
                    continue
                c = '<command-name>/rename</command-name><command-args>' + match[1][:500] + '</command-args>'
            else:
                if not include_prompt or prompt or not c.strip() or (c.lstrip().startswith('<') and not c.lstrip().startswith('<pasted_content')):
                    continue
                prompt = True
                c = c.split('\nAttached files:')[0][:1000]
            row['message'] = {'content': c}
        else:
            continue
        yield row


def read(path, end=None, session=None):
    with open(path, 'rb') as f:
        f.seek(0, 2)
        size = f.tell() if end is None else min(end, f.tell())
        f.seek(0)
        head = f.read(min(LIMIT, size))
        # A prefix may stop in the middle of a record. Never use an incomplete row.
        if size > len(head) or (head and not head.endswith(b'\n')):
            head = head.rsplit(b'\n', 1)[0] if b'\n' in head else b''
        rows = list(project(head, session=session))
        # A normal transcript needs no extra prefix. Its existing metadata pass
        # already reads native titles; seed only clear children needing provenance.
        if end is None or any(r['type'] == 'derived-from' and any(
                x.get('type') == 'claude_code_session' and x.get('via') == 'clear'
                for x in r['sessions']) for r in rows):
            yield from rows
        if end is None and size > LIMIT:
            f.seek(max(LIMIT, size - LIMIT))
            tail = f.read(LIMIT)
            # The seek might be mid-record; discarding the first line is conservative.
            tail = tail.split(b'\n', 1)[1] if b'\n' in tail else b''
            yield from project(tail, False, session=session)


if __name__ == '__main__':
    try:
        for row in read(sys.argv[1], None if sys.argv[2] == 'all' else int(sys.argv[2])):
            print(json.dumps(row, ensure_ascii=True, separators=(',', ':')))
    except OSError:
        sys.exit(1)
