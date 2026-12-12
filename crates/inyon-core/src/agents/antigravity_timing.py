"""Decorate completed agy log records with native step completion timestamps.

Only reads a primary-key metadata row for final replies and background tasks. No polling,
database copies, hooks, or persistent files; the existing tail supplies changes.
"""
import datetime
from contextlib import closing
import json
import pathlib
import signal
import sqlite3
import subprocess
import sys


def fields(data):
    def varint(at):
        value = 0
        for shift in range(0, 70, 7):
            byte = data[at]
            at += 1
            value |= (byte & 127) << shift
            if byte < 128:
                return value, at
        raise ValueError("invalid varint")

    at = 0
    while at < len(data):
        tag, at = varint(at)
        wire = tag & 7
        if wire == 0:
            value, at = varint(at)
        elif wire in (1, 2, 5):
            if wire == 2:
                size, at = varint(at)
            else:
                size = 8 if wire == 1 else 4
            if size > len(data) - at:
                raise ValueError("truncated field")
            value = data[at:at + size]
            at += size
        else:
            raise ValueError("unsupported wire type")
        yield tag >> 3, wire, value


def timestamp(data):
    parts = {key: value for key, wire, value in fields(data) if wire == 0}
    seconds, nanos = parts.get(1, 0), parts.get(2, 0)
    if not 0 < seconds < 253402300800 or not 0 <= nanos < 1000000000:
        raise ValueError("invalid timestamp")
    return seconds + nanos / 1000000000


def completion(database, record):
    # agy uses exclusive SQLite connections without a WAL on some versions.
    # Immutable reads avoid creating journal/SHM files in the agent's directory.
    # Never ignore an existing WAL, and discard a result if one appeared meanwhile.
    wal = pathlib.Path(str(database) + "-wal")
    immutable = not wal.exists()
    uri = database.as_uri() + ("?mode=ro&immutable=1" if immutable else "?mode=ro")
    with closing(sqlite3.connect(uri, uri=True, timeout=0.1)) as conn:
        row = conn.execute("SELECT status, metadata FROM steps WHERE idx = ?", (record["step_index"],)).fetchone()
    if not row or row[0] != 3 or (immutable and wal.exists()):
        return None
    # Native metadata fields: created timestamp (1), final update timestamp (8).
    # Require DONE and a matching creation time to reject stale/rewound rows.
    times = {key: timestamp(value) for key, wire, value in fields(row[1]) if wire == 2 and key in (1, 8)}
    created = datetime.datetime.fromisoformat(record["created_at"].replace("Z", "+00:00")).timestamp()
    if 1 not in times or 8 not in times or int(times[1]) != int(created) or times[8] < times[1]:
        return None
    return datetime.datetime.fromtimestamp(times[8], datetime.timezone.utc).isoformat(timespec="milliseconds")


def decorate(line, database):
    try:
        record = json.loads(line)
        if not isinstance(record, dict):
            return line
        task = record.get("type") == "GENERIC" and record.get("content", "").startswith("Created At:") and "\nTool is running as a background task with task id: " in record.get("content", "")
        reply = record.get("type") == "PLANNER_RESPONSE" and record.get("status") == "DONE" and not record.get("tool_calls") and record.get("content", "").strip()
        if not task and not reply:
            return line
        ended = completion(database, record)
        if ended:
            record["inyon_task_completed_at" if task else "inyon_completed_at"] = ended
            return json.dumps(record, ensure_ascii=False) + "\n"
    except (ValueError, TypeError, KeyError, IndexError, OSError, sqlite3.Error, OverflowError):
        pass  # Timing must never prevent reading a conversation.
    return line


def main(path):
    transcript = pathlib.Path(path)
    conversation = transcript.parents[2]
    database = conversation.parents[1] / "conversations" / (conversation.name + ".db")
    tail = subprocess.Popen(["tail", "-c", "+1", "-F", str(transcript)], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, encoding="utf-8", errors="replace")
    def stop(*_):
        raise SystemExit(0)
    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGHUP, stop)
    try:
        for line in tail.stdout:
            sys.stdout.write(decorate(line, database))
            sys.stdout.flush()
    except BrokenPipeError:
        pass
    finally:
        tail.terminate()
        try:
            tail.wait(timeout=2)
        except subprocess.TimeoutExpired:
            tail.kill()
            tail.wait()


if __name__ == "__main__":
    main(sys.argv[1])
