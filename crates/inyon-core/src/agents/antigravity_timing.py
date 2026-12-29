"""Decorate completed agy log records with native step completion timestamps.

Reads native metadata without database copies, hooks, or persistent files.
The framed reader also follows committed branch identities when rewind changes only SQLite.
"""
import datetime
import hashlib
import math
import os
import select
from contextlib import closing
import json
import pathlib
import signal
import sqlite3
import subprocess
import sys
import time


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


# The framed reader commits a complete batch before the Hub changes the visible chat.
# Checkpoints are memory-only on the Hub; the agent directory is always read-only.
CHAT_FIELDS = {"step_index", "type", "status", "content", "created_at", "thinking",
               "tool_calls", "input_tokens", "cache_read_tokens", "source"}


def prefix_hash(file, size):
    file.seek(0)
    digest = hashlib.sha256()
    remaining = size
    while remaining:
        chunk = file.read(min(remaining, 1024 * 1024))
        if not chunk:
            raise ValueError("short checkpoint")
        digest.update(chunk)
        remaining -= len(chunk)
    return digest


def open_checkpoint(path, cursor):
    file = open(path, "rb")
    stat = os.fstat(file.fileno())
    resumed = False
    digest = hashlib.sha256()
    try:
        offset = cursor["offset"]
        if (type(offset) is int and 0 <= offset <= stat.st_size
                and cursor["dev"] == stat.st_dev and cursor["ino"] == stat.st_ino):
            digest = prefix_hash(file, offset)
            aligned = offset == 0 or (file.seek(offset - 1) >= 0 and file.read(1) == b"\n")
            resumed = aligned and digest.hexdigest() == cursor["sha256"]
    except (TypeError, KeyError, ValueError, OSError):
        pass
    if not resumed:
        file.seek(0)
        digest = hashlib.sha256()
    else:
        file.seek(offset)
    return file, digest, resumed


def record_time(record):
    try:
        value = datetime.datetime.fromisoformat(record["created_at"].replace("Z", "+00:00"))
        return value.timestamp() if value.tzinfo is not None else None
    except (KeyError, TypeError, ValueError, AttributeError, OverflowError):
        return None


def apply_step(steps, fences, record):
    """A reused index with a new creation time starts a new rewind branch."""
    idx, created = record["step_index"], record_time(record)
    previous = steps.get(idx)
    old = record_time(previous) if previous else None
    if created is not None:
        if any(at <= idx and created < stamp for at, stamp in fences.items()):
            return
        if old is not None and created < old:
            return  # A late result from the abandoned branch cannot resurrect it.
        if old is not None and created > old:
            for key in [key for key in steps if key >= idx]:
                del steps[key]
            for key in [key for key in fences if key >= idx]:
                del fences[key]
            fences[idx] = created
            # Keep the boundary after deduplication, including on a cold rebuild.
            record["inyon_rewind"] = True
        elif previous and previous.get("inyon_rewind"):
            record["inyon_rewind"] = True
    steps[idx] = record


def read_batch(file, digest, database):
    # A fixed boundary prevents an active agent from postponing readiness forever.
    end = os.fstat(file.fileno()).st_size
    steps, fences = {}, {}
    while file.tell() < end:
        at = file.tell()
        line = file.readline(end - at)
        if not line.endswith(b"\n"):
            file.seek(at)  # An incomplete last line belongs to the next batch.
            break
        digest.update(line)
        try:
            record = json.loads(line)
            idx = record.get("step_index") if isinstance(record, dict) else None
            if isinstance(idx, bool) or not isinstance(idx, (int, float)) or not math.isfinite(idx):
                continue
            record = {key: value for key, value in record.items() if key in CHAT_FIELDS}
            apply_step(steps, fences, record)
        except (ValueError, TypeError, OverflowError):
            continue
    # Only the last version of each step crosses the network, with timing looked up once.
    records = [json.loads(decorate(json.dumps(record, ensure_ascii=False), database))
               for record in steps.values()]
    offset = file.tell()
    if prefix_hash(file, offset).digest() != digest.digest():
        raise ValueError("transcript changed during batch")
    stat = os.fstat(file.fileno())
    return records, {"offset": offset, "sha256": digest.hexdigest(),
                     "dev": stat.st_dev, "ino": stat.st_ino}


def native_signature(database):
    result = []
    for path in (database, pathlib.Path(str(database) + "-wal")):
        try:
            st = path.stat()
            result.append((st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns))
        except FileNotFoundError:
            result.append(None)
    return tuple(result) if result[0] else None


def native_created(prefix):
    for key, wire, value in fields(prefix):
        if key == 1 and wire == 2:
            return int(timestamp(value))
    raise ValueError("missing native creation time")


def native_snapshot(database, previous):
    """Read only changed tail identities; rebuild the small index on rewind.

    Common updates query the last primary-key row and the previous tail anchor.
    Only a first read or a replaced anchor scans all step identities (not payloads).
    """
    before = native_signature(database)
    if before is None:
        return None
    wal = pathlib.Path(str(database) + "-wal")
    uri = database.as_uri() + ("?mode=ro" if wal.exists() else "?mode=ro&immutable=1")
    with closing(sqlite3.connect(uri, uri=True, timeout=0.1)) as conn:
        conn.execute("BEGIN")
        last = conn.execute("SELECT idx FROM steps ORDER BY idx DESC LIMIT 1").fetchone()
        end = last[0] if last else -1
        old_end = max(previous, default=-1) if previous is not None else -1
        def created(row):
            idx, prefix = row
            try:
                return native_created(prefix)
            except (ValueError, IndexError, TypeError):
                # Older encoders may place the timestamp after other fields.
                full = conn.execute("SELECT metadata FROM steps WHERE idx=?", (idx,)).fetchone()
                return native_created(full[0])
        anchor = conn.execute("SELECT idx, substr(metadata,1,32) FROM steps WHERE idx=?", (old_end,)).fetchone() if old_end >= 0 else None
        reset = previous is None or end < old_end or (old_end >= 0 and (anchor is None or created(anchor) != previous[old_end]))
        result = {} if reset else (previous if end == old_end else previous.copy())
        query = "SELECT idx, substr(metadata,1,32) FROM steps" + ("" if reset else " WHERE idx > ?")
        for row in conn.execute(query, () if reset else (old_end,)):
            result[row[0]] = created(row)
    if before != native_signature(database):
        return None  # Never publish a torn immutable read or a WAL transition.
    return result, before


def native_update(previous, current):
    if previous is current:
        return None
    replace = previous is None
    changed = [[idx, stamp] for idx, stamp in current.items()
               if replace or previous.get(idx) != stamp]
    maximum = max(current, default=-1)
    if not replace and not changed and maximum == max(previous, default=-1):
        return None
    return {"inyon_agy": "native", "replace": replace, "max": maximum, "steps": changed}


def emit(value):
    sys.stdout.write(json.dumps(value, ensure_ascii=False, separators=(",", ":")) + "\n")


def fork_prefix(session):
    return pathlib.Path.home() / ".inyon" / "agy-forks" / (session + ".jsonl")


def framed(path, cursor=None):
    transcript = pathlib.Path(path)
    conversation = transcript.parents[2]
    database = conversation.parents[1] / "conversations" / (conversation.name + ".db")
    prefix = fork_prefix(conversation.name)
    file = None
    checkpoint = None
    native_view, native_sig = None, None
    native_retry = 0
    # A lost SSH connection closes stdin, even when an idle transcript prints nothing.
    try:
        while True:
            source = transcript
            if not source.is_file() and prefix.is_file():
                source = prefix
            if file is None:
                try:
                    file, digest, resumed = open_checkpoint(source, cursor)
                except FileNotFoundError:
                    if select.select([sys.stdin], [], [], 0.5)[0] and not os.read(sys.stdin.fileno(), 1):
                        return
                    continue
                emit({"inyon_agy": "begin" if resumed else "reset"})
                first = True
                native_view, native_sig = None, None
                observed = os.fstat(file.fileno())
            try:
                current = os.stat(source)
            except FileNotFoundError:
                current = None
            offset = file.tell()
            if current is None or (current.st_dev, current.st_ino) != (observed.st_dev, observed.st_ino) or current.st_size < offset or (
                    not first and current.st_size == offset and current.st_mtime_ns != observed.st_mtime_ns):
                file.close()
                file = None
                cursor = None
                continue
            records, changed = [], False
            if first or current.st_size > offset:
                try:
                    # Validate the full committed prefix after reading and timing enrichment,
                    # before emitting anything. A concurrent rewrite never becomes visible.
                    records, checkpoint = read_batch(file, digest, database)
                    if first and not resumed and source != prefix and prefix.is_file():
                        # ACP stores inherited turns in SQLite only. A new log
                        # starts at the first prompt submitted on this branch.
                        with prefix.open("rb") as inherited:
                            earlier, _ = read_batch(inherited, hashlib.sha256(), database)
                        records = earlier + records
                except (ValueError, OSError):
                    file.close()
                    file = None
                    cursor = None
                    continue
                changed = first or checkpoint["offset"] != offset
                first = False
                observed = current
            # Rewind can change SQLite while leaving the append-only log untouched.
            # Idle conversations perform only stat calls; no repeated SQLite scans.
            native = None
            try:
                signature = native_signature(database)
                if signature is not None and signature != native_sig and time.monotonic() >= native_retry:
                    snapshot = native_snapshot(database, native_view)
                    if snapshot is not None:
                        current_view, native_sig = snapshot
                        native = native_update(native_view, current_view)
                        native_view = current_view
            except (ValueError, IndexError, TypeError, OSError, sqlite3.Error, OverflowError):
                native_retry = time.monotonic() + 2  # Do not spin on locked/incompatible databases.
            for record in records:
                emit(record)
            if native is not None:
                emit(native)
            if checkpoint is not None and (changed or native is not None):
                emit({"inyon_agy": "ready", "cursor": checkpoint})
                sys.stdout.flush()
            if select.select([sys.stdin], [], [], 0.5)[0] and not os.read(sys.stdin.fileno(), 1):
                return
    except BrokenPipeError:
        pass
    finally:
        if file is not None:
            file.close()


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
    if len(sys.argv) > 2 and sys.argv[2] == "--framed":
        framed(sys.argv[1], json.loads(sys.argv[3]) if len(sys.argv) > 3 else None)
    else:
        main(sys.argv[1])
