# Appended to the single-session title reader by titles::history_script.
# Read locally in one invocation, never return full transcripts over SSH.
import os

files = []
with os.scandir('.') as entries:
    for entry in entries:
        if not re.fullmatch(r'[0-9a-fA-F-]{36}\.jsonl', entry.name):
            continue
        try:
            if entry.is_file(follow_symlinks=False):
                files.append((entry.stat().st_mtime, entry.name))
        except OSError:
            continue

for at, name in sorted(files, reverse=True)[:80]:
    try:
        rows = read(name, session=name[:-6])
        previous = None
        print('\x1e%d\t%s' % (int(at), name))
        for row in rows:
            if row != previous:
                print(json.dumps(row, ensure_ascii=True, separators=(',', ':')))
                previous = row
    except OSError:
        continue
