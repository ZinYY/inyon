"""Project remote JSONL records without changing their source byte offsets."""
import re
import sys

# These top-level diagnostics are not consumed by any chat normalizer. Anchoring
# to the first key avoids matching text inside a user message or tool result.
DIAGNOSTIC = re.compile(rb'^\s*\{\s*"type"\s*:\s*"(?:api-request(?:-blob|-shape|-route)?|data-flow-records|atis-latch|session-owner|file-history-snapshot)"\s*[,}]')
IMAGE = re.compile(rb'("data"\s*:\s*"|;base64,)[A-Za-z0-9+/=]{1024,}')


def slim_line(line):
    # Keep a valid placeholder, including for the final line: readers must commit
    # its original byte count even when there is no later record to flush it.
    if DIAGNOSTIC.match(line):
        # A tiny marker lets a pending missing answer retry its native snapshot
        # index. Request payloads, credentials and repeated context stay local.
        return b'{"type":"api-request"}\n' if re.match(rb'^\s*\{\s*"type"\s*:\s*"api-request"\s*[,}]', line) else b'{}\n'
    return IMAGE.sub(lambda m: m.group(1) + '…'.encode(), line) if b'base64' in line else line


if __name__ == '__main__':
    for line in sys.stdin.buffer:
        sys.stdout.buffer.write(b'\x1e%d\n' % len(line) + slim_line(line))
        sys.stdout.buffer.flush()
