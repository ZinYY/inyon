"""Bounded Past Sessions scan. Avoid thousands of individual stat/head processes on macOS."""
import heapq
import json
import os
from pathlib import Path
import re
import sys


def recent(root):
    for directory, _, files in os.walk(root / 'sessions'):
        for name in files:
            if name.startswith('rollout-') and name.endswith('.jsonl'):
                path = os.path.join(directory, name)
                try:
                    yield os.stat(path).st_mtime, path
                except OSError:
                    continue


def list_sessions(root, cwd):
    names = {}
    try:
        with (root / 'session_index.jsonl').open('rb') as index:
            for line in index:
                try:
                    entry = json.loads(line)
                    if entry.get('thread_name'):
                        names[entry['id']] = entry['thread_name']
                except (ValueError, KeyError, AttributeError, TypeError):
                    continue
    except OSError:
        pass
    count = 0
    titles = {}
    needle = json.dumps(cwd, ensure_ascii=False).encode()
    for stamp, path in heapq.nlargest(2000, recent(root)):
        try:
            with open(path, 'rb') as f:
                head = f.readline(4096)
                if needle not in head and b'\\u' not in head:
                    continue
                if not head.endswith(b'\n'):
                    head += f.readline(2 * 1024 * 1024)
                meta = json.loads(head)['payload']
                if meta.get('cwd') != cwd or meta.get('source') not in (None, 'cli', 'vscode'):
                    continue
                key = meta['id']
                title = names.get(key)
                prompt = b''
                if title:
                    titles[key] = title
                else:
                    for line in f.read(262144).splitlines():
                        if b'"role":"user"' in line and not re.search(
                                rb'"text":"\s*<(environment_context|user_instructions|user_shell_command|codex_internal_context)', line):
                            prompt = line[:2400]
                            break
                print('\036%d\t%s' % (stamp, path))
                print(prompt.decode('utf-8', 'replace'))
                count += 1
                if count >= 80:
                    break
        except (OSError, ValueError, KeyError, TypeError, AttributeError):
            continue
    print('\036@@INDEX')
    for key, title in titles.items():
        print(json.dumps({'id': key, 'thread_name': title}))


if __name__ == '__main__':
    list_sessions(Path(sys.argv[1]), sys.argv[2])
