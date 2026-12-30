"""One-shot native forks on the machine owning the pane.

The hub supplies only the currently identified transcript, cwd, and message
identity. Neither the prompt nor an action is sent to the source terminal.
The per-agent helpers preceding this file are shared with Inyon's readers.
"""
from contextlib import contextmanager
from pathlib import Path
import hashlib
import json
import os
import re
import subprocess
import sys
import threading
import uuid


def require(ok, reason="The selected message changed. Refresh the conversation and try again."):
    if not ok:
        raise ValueError(reason)


def child_id(source, value):
    require(value and str(uuid.UUID(value)) == value and value != source,
            "The agent did not create an independent session.")
    return value


@contextmanager
def client(args, cwd):
    proc = subprocess.Popen(args, cwd=cwd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.DEVNULL, encoding="utf-8")
    timer = threading.Timer(65, proc.kill)
    timer.start()
    serial = 0

    def call(method, params, notify=False):
        nonlocal serial
        serial += 1
        request = {"jsonrpc": "2.0", "method": method, "params": params}
        if not notify:
            request["id"] = serial
        proc.stdin.write(json.dumps(request) + "\n")
        proc.stdin.flush()
        if notify:
            return
        for line in proc.stdout:
            response = json.loads(line)
            if "method" in response or response.get("id") != serial:
                continue
            if "error" in response:
                raise ValueError(method + ": " + str(response["error"].get("message", "failed"))[:220])
            return response["result"]
        raise ValueError(method + " did not finish. Check the local CLI version.")

    try:
        yield call
    finally:
        timer.cancel()
        proc.stdin.close()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
        proc.stdout.close()


def codex_message_id(msg, stamp):
    if msg.get("id"):
        return msg["id"]
    encoded = json.dumps(msg, ensure_ascii=False, separators=(",", ":")).encode()
    return stamp + ":message:" + hashlib.sha256(encoded).hexdigest()[:8]


def codex_turn(path, message, ts, replies=None, inputs=None):
    # A fork or rewind can inherit a bounded prefix of an older segment.
    root = next(p for p in path.parents if p.name == "sessions")
    seen, bound = set(), None
    while path not in seen:
        seen.add(path)
        active, has_prompt, answer = None, False, None
        with (segment(path) if path.suffix == ".zst" else path.open("rb")) as stream:
            header = stream.readline()
            if bound is not None:
                bound -= len(header)
            head = json.loads(header)
            base = head["payload"].get("history_base")
            for line in stream:
                if bound is not None:
                    bound -= len(line)
                    if bound < 0:
                        break
                if b'task_started' not in line and b'turn_context' not in line and b'"user"' not in line:
                    if replies is None or (b'"assistant"' not in line and b'task_complete' not in line and b'turn_aborted' not in line):
                        continue
                row = json.loads(line)
                msg = row.get("payload") or {}
                if row.get("type") == "turn_context" or msg.get("type") == "task_started":
                    if msg.get("turn_id") and active != msg["turn_id"]:
                        active, has_prompt, answer = msg["turn_id"], False, None
                if replies is not None:
                    if row.get("type") == "event_msg" and msg.get("type") in ("task_complete", "turn_aborted"):
                        if active and answer in replies and msg.get("type") == "task_complete" and msg.get("turn_id", active) == active:
                            replies[answer] = active
                        answer = None
                    elif row.get("type") == "response_item" and msg.get("type") == "message":
                        if msg.get("role") == "user":
                            answer = None
                        elif msg.get("role") == "assistant":
                            answer = None
                            if msg.get("phase") in (None, "final_answer"):
                                stamp = row.get("timestamp", "")
                                answer = (codex_message_id(msg, stamp), stamp)
                    if not inputs:
                        continue
                if row.get("type") != "response_item" or msg.get("type") != "message" or msg.get("role") != "user":
                    continue
                text = "".join(x.get("text", "") for x in msg.get("content", []) if isinstance(x, dict)).strip()
                if text.startswith(("<environment_context", "<user_instructions", "<user_shell_command",
                                    "<codex_internal_context", "<send_user_message_question_reply")):
                    continue
                if inputs is not None:
                    stamp = row.get("timestamp", "")
                    key = (codex_message_id(msg, stamp), stamp)
                    if key in inputs:
                        inputs[key] = bool(active and not has_prompt)
                elif row.get("timestamp") == ts and codex_message_id(msg, ts) == message:
                    require(active, "Turn not identified")
                    require(not has_prompt, "Only the first input per turn")
                    return active
                has_prompt = True
        if not base or (replies is not None and all(replies.values()) and (not inputs or all(v is not None for v in inputs.values()))):
            break
        prev = str(uuid.UUID(base["thread_id"]))
        bound = int(base["end_byte_offset"])
        files = [f for f in root.glob("*/*/*/rollout-*" + prev + ".jsonl*")
                 if f not in seen and f.name.endswith((".jsonl", ".jsonl.zst"))]
        require(len(files) == 1)
        path = files[0]
    if replies is not None:
        return
    raise ValueError("Cannot locate this Codex turn in the current history.")


def codex_point(data):
    source = data["sessionId"]
    path = Path(data["transcript"])
    require(source in path.name)
    return codex_turn(path, data["message"], data["ts"])


def codex(data, turn):
    source = data["sessionId"]
    path = Path(data["transcript"])
    env_home = next(p.parent for p in path.parents if p.name == "sessions")
    os.environ["CODEX_HOME"] = str(env_home)
    with client([data["binary"], "app-server", "--listen", "stdio://"], data["dir"]) as rpc:
        rpc("initialize", {"clientInfo": {"name": "inyon", "version": "1.0"},
                           "capabilities": {"experimentalApi": True}})
        rpc("initialized", {}, True)
        def turns(thread):
            cursor = None
            while True:
                page = rpc("thread/turns/list", {"threadId": thread, "cursor": cursor, "sortDirection": "desc",
                                                "itemsView": "notLoaded", "limit": 100})
                yield from (item["id"] for item in page["data"])
                if not page.get("nextCursor"):
                    return
                require(cursor != page["nextCursor"])
                cursor = page["nextCursor"]
        original = turns(source)
        require(any(t == turn for t in original))
        after = data.get("afterReply")
        previous = turn if after else next(original, None)
        boundary = "lastTurnId" if after else "beforeTurnId"
        result = rpc("thread/fork", {"threadId": source, boundary: turn, "cwd": data["dir"],
                                     "excludeTurns": True, "deferGoalContinuation": True})
        new = child_id(source, result["thread"]["id"])
        require(next(turns(new), None) == previous, "Codex could not verify the fork boundary. Update Codex and try again.")
        rpc("thread/name/set", {"threadId": new, "name": data["title"]})
        return new


def claude_parent(row, known):
    require(not row.get("isSidechain") and not row.get("isMeta"))
    parent = row.get("parentUuid")
    require(parent is None or parent in known, "Claude has not saved the previous reply yet.")
    return parent


def claude_point(data):
    path = Path(data["transcript"])
    require(path.stem == data["sessionId"] and path.parent.parent.name == "projects")
    message = data["message"]
    with path.open("rb") as stream:
        branch = index(stream, windows_psmux=data["windows"])
        require(message in branch["known"], "This Claude message is not on the current saved branch.")
        stream.seek(0)
        for line in stream:
            if message.encode() not in line:
                continue
            row = json.loads(line)
            if row.get("uuid") == message and row.get("type") == "user":
                require(row.get("timestamp", "") == data.get("ts", ""))
                return claude_parent(row, branch["known"])
    raise ValueError("Cannot find the selected Claude prompt.")


def claude(data, parent):
    if parent is None:
        return None
    # The SDK persists a new independent session including the parent.
    sys.exit(main(dict(data, upToMessageId=parent)))


def agy_history(data):
    source = data["sessionId"]
    path = Path(data["transcript"])
    require(path.parents[2].name == source)
    db = path.parents[4] / "conversations" / (source + ".db")
    steps, fences = {}, {}
    for log in (fork_prefix(source), path):
        if not log.is_file():
            continue
        with log.open("rb") as stream:
            for line in stream:
                if not line.endswith(b"\n"):
                    break
                row = json.loads(line)
                if isinstance(row.get("step_index"), int):
                    apply_step(steps, fences, {k:v for k,v in row.items() if k in CHAT_FIELDS})
    current = native_snapshot(db, None)
    require(current, "Antigravity history changed during the read. Please retry.")
    # A missing step could hide a user turn. Keep only the continuous,
    # verified prefix, including inherited steps from a native fork.
    records = {}
    for i, row in sorted(steps.items()):
        created = record_time(row)
        if i != len(records) or created is None or current[0].get(i) != int(created):
            break
        records[i] = row
    return db, records, current


def agy_completed_reply(row):
    return (row.get("type") == "PLANNER_RESPONSE" and row.get("status") == "DONE"
            and not row.get("tool_calls") and bool((row.get("content") or "").strip()))


def agy_inputs(records, keys):
    # Keep the previous response within the same user turn. None is a
    # valid boundary for the initial prompt; absent keys are ineligible.
    points = {}
    seen_user, reply = False, None
    for i, row in records.items():
        if row["type"] == "PLANNER_RESPONSE":
            reply = i if agy_completed_reply(row) else None
        elif row["type"] == "USER_INPUT":
            key = ("s" + str(i), row.get("created_at"))
            # The initial prompt starts empty. Subsequent prompts need a
            # response since the previous prompt, never one from an older turn.
            if key in keys and ((not seen_user and reply is None) or (seen_user and reply is not None)):
                points[key] = reply
            seen_user, reply = True, None
    return points


def agy_point(data):
    require(re.fullmatch(r"s[0-9]+", data["message"]))
    at = int(data["message"][1:])
    db, records, current = agy_history(data)
    key = (data["message"], data["ts"])
    require(at in records, "Incomplete Antigravity history. Refresh and try again.")
    target = records[at]
    require(target.get("type") == "USER_INPUT" and target.get("created_at") == data["ts"])
    points = agy_inputs(records, {key})
    require(key in points, "Antigravity has no completed reply before this message.")
    if points[key] is None:
        return None
    return db, at, records, current, points[key]


def agy(data, point):
    if point is None:
        return None
    source = data["sessionId"]
    db, at, records, current, reply = point
    # Avoid waiting for the short-lived ACP helper to flush telemetry on
    # shutdown. Probe support before opening anything; never retry session/fork.
    args = [data["binary"], "acp"]
    try:
        help_text = subprocess.run(args + ["--help"], cwd=data["dir"], stdin=subprocess.DEVNULL,
                                   stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=2).stdout
        if b"--disable-telemetry " in help_text:
            args.append("--disable-telemetry")
    except (OSError, subprocess.TimeoutExpired):
        pass
    with client(args + ["--stdio"], data["dir"]) as rpc:
        init = rpc("initialize", {"protocolVersion": 1, "clientCapabilities": {}})
        require("fork" in init["agentCapabilities"].get("sessionCapabilities", {}), "Update Antigravity to support native forks.")
        result = rpc("session/fork", {"sessionId": source, "cwd": data["dir"], "mcpServers": [],
                     "_meta": {"jetbrains": {"air": {"fork": {"messageId": "step-" + str(reply)}}}}})
        new = child_id(source, result["sessionId"])
    child = native_snapshot(db.with_name(new + ".db"), None)
    require(child and reply in child[0] and max(child[0]) < at and
            all(current[0].get(i) == stamp for i, stamp in child[0].items()),
            "Antigravity did not confirm the requested boundary. Please update the CLI.")
    # ACP copies the native DB, but not the inherited diagnostic transcript.
    # Cache only verified, displayable steps. Never write to the agent's files.
    output = fork_prefix(new)
    output.parent.mkdir(parents=True, mode=0o700, exist_ok=True)
    with os.fdopen(os.open(output, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "w") as f:
        for i,r in records.items():
            if i in child[0]:
                print(json.dumps(r, ensure_ascii=False, separators=(",", ":")), file=f)
    return new


def fork_points(data, keys, inputs, rewinds=None):
    # One host-side read for a viewport of buttons. Re-run for the exact
    # selected identity on click, even if the UI already checked this point.
    points = dict.fromkeys(keys)
    path = Path(data["transcript"])
    source = data["sessionId"]
    if data["kind"] == "codex":
        require(source in path.name)
        codex_turn(path, None, None, points, inputs)
    elif data["kind"] == "claude":
        require(path.stem == source and path.parent.parent.name == "projects")
        try:
            sdk_runtime()
            sdk = True
        except ValueError:
            if not inputs:
                raise
            sdk = False
        wanted = {key.rsplit(":", 1)[0] for key, _ in keys} | {key for key, _ in inputs}
        with path.open("rb") as stream:
            known = set(index(stream, windows_psmux=data["windows"])["known"])
            wanted.intersection_update(known)
            stream.seek(0)
            for line in stream:
                if not wanted:
                    break
                if b'"assistant"' not in line and (not inputs or b'"user"' not in line):
                    continue
                row = json.loads(line)
                uid = row.get("uuid")
                if uid not in wanted:
                    continue
                if row.get("type") == "user":
                    key = (uid, row.get("timestamp", ""))
                    if key in inputs:
                        try:
                            first = claude_parent(row, known) is None
                            if rewinds is not None:
                                rewinds.add(key)  # The native picker does not require the fork SDK.
                            inputs[key] = first or sdk
                        except ValueError:
                            inputs[key] = False
                    wanted.discard(uid)
                    continue
                if not sdk or row.get("type") != "assistant" or row.get("isSidechain") or row.get("isMeta"):
                    continue
                msg = row.get("message") or {}
                blocks = msg.get("content")
                if not isinstance(blocks, list) or msg.get("stop_reason") in ("tool_use", "pause_turn") or msg.get("model") == "<synthetic>":
                    continue
                visible = [b for b in blocks if isinstance(b, dict) and b.get("type") in ("text", "thinking", "tool_use")
                           and (b["type"] == "tool_use" or (b.get(b["type"]) or "").strip())]
                key = (uid + ":" + str(len(visible)-1), row.get("timestamp", ""))
                if key in points and visible and visible[-1]["type"] == "text" and not any(b["type"] == "tool_use" for b in visible):
                    points[key] = uid
                wanted.discard(uid)
    elif data["kind"] == "antigravity":
        db, records, current = agy_history(data)
        if inputs:
            for key in agy_inputs(records, inputs):
                inputs[key] = True
        for key in points:
            match = re.fullmatch(r"s([0-9]+):x", key[0])
            if not match:
                continue
            at = int(match[1])
            row = records.get(at, {})
            if row.get("created_at") == key[1] and agy_completed_reply(row):
                points[key] = (db, at + 1, records, current, at)
    return points


def resolve(data):
    if data.get("afterReply"):
        key = (data["message"], data["ts"])
        point = fork_points(data, [key], {})[key]
        require(point is not None, "Cannot fork here. Select a saved, completed reply.")
        return point
    return {"claude": claude_point, "codex": codex_point, "antigravity": agy_point}[data["kind"]](data)


def check(data):
    # Only read history. Never start an agent, fork a thread or write any files.
    if data.get("afterReply") or data.get("inputIndices"):
        keys = [(data["message"], data["ts"])] + [tuple(k) for k in data.get("also", [])]
        before = set(data.get("inputIndices", []))
        inputs = {keys[i]: None for i in before}
        rewinds = set()
        points = fork_points(data, [k for i,k in enumerate(keys) if i not in before], inputs, rewinds)
        result = {"available": [bool(inputs[k]) if i in before else points[k] is not None for i,k in enumerate(keys)]}
        if before:
            result["rewindable"] = [i in before and (bool(inputs[k]) or k in rewinds) for i,k in enumerate(keys)]
        return result
    rewind = False
    try:
        point = resolve(data)
        rewind = True
        if data["kind"] == "claude" and point is not None:
            sdk_runtime()
        return {"canFork": True, "canRewind": True}
    except ValueError as error:
        return {"canFork": False, "canRewind": rewind, "reason": str(error)[:160]}


if __name__ == "__main__":
    try:
        data = json.loads(sys.argv[1])
        if data.get("checkOnly"):
            print(json.dumps(check(data)))
        else:
            point = resolve(data)
            result = {"claude": claude, "codex": codex, "antigravity": agy}[data["kind"]](data, point)
            print(json.dumps({"sessionId": result}))
    except Exception as error:
        print(str(error)[:320], file=sys.stderr)
        sys.exit(1)
