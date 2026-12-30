"""Run the local ACP helper under the same tmux server as the interactive
macOS session. An SSH login can have a different sign-in context. Never
retry a fork, copy credentials, or put the request in a shell command."""
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tempfile


def run(pane, request, source):
    if not re.fullmatch(r'%[0-9]+', pane):
        raise ValueError('Invalid tmux target')
    with tempfile.TemporaryDirectory(prefix='inyon-acp-', dir='/tmp') as tmp:
        root = Path(tmp)
        (root / 'helper.py').write_bytes(source)
        (root / 'request').write_text(request, encoding='utf-8')
        (root / 'run').write_text(
            'cd ' + shlex.quote(tmp) + ' || exit 1\n' +
            shlex.quote(sys.executable) + ' -I -S helper.py "$(cat request)" > result 2> error\n' +
            'echo $? > status\n', encoding='utf-8')
        result = subprocess.run(['tmux', 'run-shell', '-t', pane, '/bin/sh ' + shlex.quote(tmp + '/run')],
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=80)
        if result.returncode or not (root / 'status').exists():
            raise ValueError('Could not verify the tmux ACP helper. Check native history before retrying.')
        if (root / 'status').read_text().strip() != '0':
            raise ValueError((root / 'error').read_text(errors='replace')[:320] or 'ACP fork failed.')
        return (root / 'result').read_text()


if __name__ == '__main__':
    try:
        print(run(sys.argv[1], sys.argv[2], sys.stdin.buffer.read()))
    except (ValueError, OSError, subprocess.SubprocessError) as exc:
        print(str(exc)[:320], file=sys.stderr)
        sys.exit(1)
