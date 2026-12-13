"""Read a kept prefix of an immutable compressed Codex history segment.

Executed on demand, never extracts or changes the original rollout. slim_line is
provided by transcript_slim.py; byte markers refer to the uncompressed source.
"""
import contextlib
import shutil
import subprocess
import sys
from pathlib import Path


@contextlib.contextmanager
def segment(path):
    # New Python has a standard decoder; older machines commonly have zstd.
    try:
        from compression import zstd
    except ImportError:
        zstd = None
    if zstd is not None:
        with zstd.open(path, 'rb') as source:
            yield source
        return
    executable = shutil.which('zstd') or next((p for p in
        ('/opt/homebrew/bin/zstd', '/usr/local/bin/zstd', '/usr/bin/zstd') if Path(p).is_file()), None)
    if executable is None:
        raise RuntimeError('Reading compressed Codex history requires zstd or Python 3.14+')
    process = subprocess.Popen([executable, '-dc', '--', path], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    try:
        yield process.stdout
    finally:
        process.stdout.close()
        # A kept prefix usually ends before EOF. Stop only our own decompressor.
        if process.poll() is None:
            process.terminate()
        try:
            process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def read_segment(path, bound, output):
    with segment(path) as source:
        if bound == 'head':
            output.write(slim_line(source.readline()))
            return
        remaining = int(bound)
        if remaining < 0:
            raise ValueError('Negative history boundary')
        while remaining:
            line = source.readline(remaining)
            if not line:
                raise EOFError('Compressed Codex history ended before its kept boundary')
            remaining -= len(line)
            output.write(b'\x1e%d\n' % len(line) + slim_line(line))


if __name__ == '__main__':
    try:
        read_segment(sys.argv[1], sys.argv[2], sys.stdout.buffer)
    except (OSError, RuntimeError, ValueError, EOFError) as error:
        print(str(error), file=sys.stderr)
        sys.exit(1)
