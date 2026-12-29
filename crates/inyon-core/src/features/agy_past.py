"""Read AGY summaries without creating WAL files, even after the last writer closes."""
from contextlib import closing
import json
from pathlib import Path
import re
import sqlite3
import sys


def summaries(path, sql):
    wal = path.with_name(path.name + '-wal')
    for _ in range(3):
        active = wal.exists()
        before = path.stat()
        mode = '?mode=ro' if active else '?mode=ro&immutable=1'
        with closing(sqlite3.connect(path.as_uri() + mode, uri=True, timeout=1)) as conn:
            conn.row_factory = sqlite3.Row
            rows = [dict(r) for r in conn.execute(sql)]
        after = path.stat()
        if active or (not wal.exists() and (before.st_ino, before.st_size, before.st_mtime_ns) ==
                      (after.st_ino, after.st_size, after.st_mtime_ns)):
            return rows
    raise RuntimeError('Antigravity session index changed during lookup')


if __name__ == '__main__':
    rows = summaries(Path(sys.argv[1]), sys.argv[2])
    for row in rows:
        sid = row.get('id', '')
        if not row.get('title') and re.fullmatch('[a-fA-F0-9-]{36}', sid):
            prefix = Path.home() / '.inyon/agy-forks' / (sid + '.jsonl')
            if prefix.is_file():
                row['title'] = 'Fork · ' + (row.get('preview') or sid)
    print(json.dumps(rows))
