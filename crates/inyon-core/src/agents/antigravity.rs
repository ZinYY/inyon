//! Port of agents/antigravity.ts: Antigravity CLI's (`agy`) transcript into chat items, and its
//! status line payload into the agent's status.
//!
//! agy keeps each conversation under
//! `~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript_full.jsonl`
//! (older versions only have the truncated `transcript.jsonl`): one line per
//! step, with a step_index. A model step (PLANNER_RESPONSE) carries its text, thinking and tool
//! calls (each argument value JSON-encoded on its own); the steps that follow hold the tools'
//! results, in order.

use std::collections::{BTreeMap, HashMap, VecDeque};

use indexmap::IndexMap;
use inyon_protocol::{AgentStatus, BackgroundTask, ChatGoal, ChatItem, NoticeLevel, Num, RateWindow, TaskStatus, TaskType, ToolResultMeta};
use serde::Serialize;
use serde_json::{Map, Value};

use super::status::empty_status;
use crate::claude::transcript::{numbered, result_meta, stdout_meta, string_of, text_block, thinking_block, tool_block, Base, ToolCall, TranscriptMeta};
use crate::js::json::{self, obj, s, value_string, Js};
use crate::js::{date, js_round, JsStr};
use crate::re;
use crate::tmux::tmux::AgyStatusPane;
use crate::hosts::host::{shq, ExecOptions, Host};

pub fn agy_tail_command(path: &str) -> String {
    format!("if python3 -c 'import sqlite3' >/dev/null 2>&1; then exec python3 -u -c {} {}; else exec tail -c +1 -F {} 2>/dev/null; fi",
        shq(include_str!("antigravity_timing.py")), shq(path), shq(path))
}

/// A complete initial snapshot followed by committed deltas. Stdin ownership lets an
/// idle remote reader exit immediately when its Hub subscriber disconnects.
pub fn agy_stream_command(path: &str, cursor: Option<&Value>) -> String {
    format!("for p in python3 python; do if \"$p\" -c 'import sqlite3' </dev/null >/dev/null 2>&1; then exec \"$p\" -u -c {} {} --framed {}; fi; done; exit 1",
        shq(include_str!("antigravity_timing.py")), shq(path), shq(&cursor.map(Value::to_string).unwrap_or_else(|| "null".into())))
}

pub fn agy_transcript(home: &str, id: &str, full: bool) -> String {
    let name = if full { "transcript_full.jsonl" } else { "transcript.jsonl" };
    format!("{home}/.gemini/antigravity-cli/brain/{id}/.system_generated/logs/{name}")
}

fn decode(v: &Value) -> Value {
    match v {
        Value::String(s) => json::parse(s).unwrap_or_else(|| v.clone()),
        _ => v.clone(),
    }
}

/// Antigravity tool names → the names Inyon's tool rows know.
pub fn map_agy_tool(name: &str, raw: &Map<String, Value>) -> ToolCall {
    let a: Map<String, Value> = raw.iter().map(|(k, v)| (k.clone(), decode(v))).collect();
    let a = &a;
    let get = |k: &str| a.get(k).cloned();
    let first = |ks: &[&str]| ks.iter().find_map(|k| a.get(*k).filter(|v| !v.is_null()).cloned());
    let description = first(&["toolSummary", "Description"]);
    let call = |name: &str, input: Value| ToolCall { name: name.into(), input };
    match name {
        "run_command" => call("Bash", obj([("command", get("CommandLine")), ("description", description), ("cwd", get("Cwd"))])),
        "view_file" | "read_file" => call("Read", obj([("file_path", first(&["Path", "AbsolutePath", "TargetFile"]))])),
        "manage_task" if get("Action").as_ref().and_then(Value::as_str) == Some("status") => call("TaskOutput", obj([("task_id", get("TaskId"))])),
        "write_to_file" => call("Write", obj([("file_path", get("TargetFile")), ("content", get("CodeContent").filter(Value::is_string))])),
        "replace_file_content" => call(
            "Edit",
            obj([
                ("file_path", first(&["TargetFile", "AbsolutePath"])),
                ("old_string", get("TargetContent")),
                ("new_string", get("ReplacementContent")),
                ("description", description),
            ]),
        ),
        "multi_replace_file_content" => {
            let chunks = a.get("ReplacementChunks").and_then(Value::as_array).cloned().unwrap_or_default();
            let edits = chunks.iter().map(|c| obj([("old_string", Some(c).at("TargetContent").cloned()), ("new_string", Some(c).at("ReplacementContent").cloned())])).collect();
            call("MultiEdit", obj([("file_path", first(&["TargetFile", "AbsolutePath"])), ("edits", Some(Value::Array(edits)))]))
        }
        "grep_search" => call("Grep", obj([("pattern", first(&["Query", "SearchPattern", "Pattern"])), ("path", first(&["SearchPath", "SearchDirectory"]))])),
        "find_by_name" => call("Glob", obj([("pattern", first(&["Pattern", "SearchPattern", "Query"])), ("path", first(&["SearchDirectory", "SearchPath"]))])),
        "list_dir" => call("LS", obj([("path", first(&["DirectoryPath", "AbsolutePath"]))])),
        "search_web" => call("WebSearch", obj([("query", first(&["query", "Query"]))])),
        "read_url_content" => call("WebFetch", obj([("url", first(&["Url", "url"]))])),
        "invoke_subagent" | "browser_subagent" => {
            let description = description.or_else(|| first(&["Name"])).unwrap_or_else(|| s("Subagent"));
            call("Task", obj([("description", Some(description)), ("prompt", first(&["Prompt", "Task", "Instruction"]))]))
        }
        _ => {
            let mut rest: Map<String, Value> = a.iter().filter(|(k, _)| *k != "toolAction" && *k != "toolSummary").map(|(k, v)| (k.clone(), v.clone())).collect();
            if let Some(d) = description.filter(|d| Some(d).truthy()) {
                rest.insert("description".into(), d);
            }
            call(name, Value::Object(rest))
        }
    }
}

/// `content.replace(/<([A-Z_]+)>[\s\S]*?<\/\1>/g, '')`, by hand (the pattern has a back reference).
fn drop_tags(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    let mut at = 0;
    while at < content.len() {
        let rest = &content[at..];
        let Some(m) = re!(r"<([A-Z_]+)>").captures(rest) else { break };
        let whole = m.get(0).expect("match");
        let close = format!("</{}>", &m[1]);
        match rest[whole.end()..].find(&close) {
            Some(end) => {
                out.push_str(&rest[..whole.start()]);
                at += whole.end() + end + close.len();
            }
            None => {
                // no closing tag for this one: it stays, and the search goes on after its "<"
                let skip = whole.start() + 1;
                out.push_str(&rest[..skip]);
                at += skip;
            }
        }
    }
    out.push_str(&content[at.min(content.len())..]);
    out
}

/// The text you typed, without the request wrapper and the metadata agy appends.
pub fn user_text(content: &str) -> String {
    if let Some(m) = re!(r"<USER_REQUEST>\n?([\s\S]*?)\n?<\/USER_REQUEST>").captures(content) {
        return m[1].jtrim().to_owned();
    }
    drop_tags(content).jtrim().to_owned()
}

struct ResultText {
    text: String,
    stdout: Option<String>,
    error: bool,
}

/// Tool output without the "Created At / Completed At" header agy puts first.
fn result_text(content: &str) -> ResultText {
    let text = re!(r"^(?:(?:Created|Completed) At: [^\n]*\n)+\n?").replace(content, "").jtrim_end().to_owned();
    let code = re!(r"exited with code (-?\d+)").captures(&text).map(|c| c[1].to_owned());
    let out = re!(r"(?:^|\n)(?:Output|Command output):\n([\s\S]*)$").captures(&text);
    ResultText {
        stdout: out.map(|o| o[1].replace("\r\n", "\n").jtrim_end().to_owned()),
        error: code.is_some_and(|c| c != "0") || re!(r"^(error|failed)\b", "i").is_match(&text),
        text,
    }
}

const GOAL_DONE: &str = "<!-- GOAL_COMPLETE -->";

/// Holds an Antigravity conversation in memory; later lines for the same step replace earlier ones.
#[derive(Debug, Clone, Default)]
pub struct AntigravityDoc {
    steps: BTreeMap<StepIndex, Value>,
    rewind_fences: BTreeMap<StepIndex, f64>,
    native_steps: Option<BTreeMap<StepIndex, i64>>,
}

/// A `step_index` as the TS's `Map<number, …>` keys it: any number, 3.5 apart from 3, -0 the same
/// as 0, and in numeric order once sorted.
#[derive(Debug, Clone, Copy)]
struct StepIndex(f64);

impl PartialEq for StepIndex {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for StepIndex {}
impl PartialOrd for StepIndex {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for StepIndex {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // + 0.0 turns -0 into 0
        (self.0 + 0.0).total_cmp(&(other.0 + 0.0))
    }
}

impl std::fmt::Display for StepIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&crate::js::fmt_number(self.0))
    }
}

impl AntigravityDoc {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn apply(&mut self, rec: &Value) {
        if rec.get("inyon_agy").and_then(Value::as_str) == Some("native") {
            let Some(replace) = rec.get("replace").and_then(Value::as_bool) else { return };
            let Some(max) = rec.get("max").and_then(Value::as_i64).filter(|n| *n >= -1) else { return };
            let Some(rows) = rec.get("steps").and_then(Value::as_array) else { return };
            let rows: Option<Vec<_>> = rows.iter().map(|r| {
                let pair = r.as_array().filter(|r| r.len() == 2)?;
                let idx = pair[0].as_i64().filter(|i| *i >= 0 && *i <= max)?;
                let stamp = pair[1].as_i64().filter(|i| *i > 0)?;
                Some((StepIndex(idx as f64), stamp))
            }).collect();
            let Some(rows) = rows else { return };
            if replace { self.native_steps = Some(BTreeMap::new()); }
            if let Some(steps) = self.native_steps.as_mut() {
                steps.retain(|i, _| *i <= StepIndex(max as f64));
                steps.extend(rows);
            }
            return;
        }
        if let Some(i) = Some(rec).at("step_index").num().filter(|i| i.is_finite()) {
            let index = StepIndex(i);
            let created = rec.get("created_at").and_then(Value::as_str).map(date::parse).filter(|t| t.is_finite());
            let old = self.steps.get(&index).and_then(|r| r.get("created_at")).and_then(Value::as_str).map(date::parse).filter(|t| t.is_finite());
            if let Some(created) = created {
                if self.rewind_fences.range(..=index).any(|(_, at)| created < *at)
                    || old.is_some_and(|at| created < at) { return; }
                if (rec.get("inyon_rewind").and_then(Value::as_bool) == Some(true)
                    && !self.rewind_fences.get(&index).is_some_and(|at| *at >= created))
                    || old.is_some_and(|at| created > at) {
                    // AGY appends the new branch to its diagnostic log, reusing indexes.
                    // Drop the abandoned suffix; ordinary updates retain their creation time.
                    self.steps.retain(|key, _| *key < index);
                    self.rewind_fences.retain(|key, _| *key < index);
                    self.rewind_fences.insert(index, created);
                }
            }
            self.steps.insert(index, rec.clone());
        }
    }

    pub fn items(&self, meta: &mut TranscriptMeta) -> Vec<ChatItem> {
        let mut out: Vec<ChatItem> = vec![];
        let mut pending: VecDeque<(String, String)> = VecDeque::new();
        meta.stats.turns = 0;
        meta.stats.started_at = None;
        meta.goal = None;
        meta.tasks.clear();
        let mut calls: HashMap<String, ToolCall> = HashMap::new();
        // Native schedule tasks finish by delivering their message, or are canceled
        // when their named condition finishes. They do not emit shell exit notices.
        let mut timers: HashMap<String, Option<String>> = HashMap::new();
        let mut turn_started = None;
        for (idx, step) in &self.steps {
            if let Some(native) = &self.native_steps {
                let created = step.get("created_at").and_then(Value::as_str).map(date::parse).filter(|t| t.is_finite());
                if !native.get(idx).is_some_and(|stamp| created.is_some_and(|t| (t / 1000.0).floor() as i64 == *stamp)) {
                    continue;
                }
            }
            let s = Some(step);
            let content = s.at("content").str().unwrap_or("");
            let base = Base::new(format!("s{idx}"), string_of(s.at("created_at")).unwrap_or_default());
            let timestamp = date::parse(&base.ts);
            if timestamp.is_finite() && meta.stats.started_at.as_deref().is_none_or(|st| st.is_empty() || timestamp < date::parse(st)) {
                meta.stats.started_at = date::to_iso(timestamp);
            }
            let kind = s.at("type").str();
            if kind == Some("USER_INPUT") {
                turn_started = timestamp.is_finite().then_some(timestamp);
                if let Some(m) = re!(r"`Model Selection` from .*? to (.+?)\. ").captures(content) {
                    meta.model = Some(m[1].to_owned());
                }
                let text = user_text(content);
                // "/goal …" keeps agy working until it writes the GOAL_COMPLETE marker
                if let Some(g) = re!(r"^\/goal\s+([\s\S]+)$").captures(&text) {
                    let condition = g[1].jtrim().to_owned();
                    meta.goal = Some(ChatGoal { condition: condition.clone(), met: false, reason: None, status: None, ts: base.ts.clone() });
                    out.push(base.goal(condition, false, None, None));
                } else if !text.is_empty() {
                    out.push(base.user(text, 0));
                }
                pending.clear();
                continue;
            }
            if kind == Some("PLANNER_RESPONSE") {
                // A failed stream retains its partial text in the log, while the
                // CLI discards it and retries as a new step. It is not a reply,
                // an executed tool call, or proof that a goal was completed.
                if s.at("status").str() == Some("ERROR") {
                    out.push(base.notice(NoticeLevel::Warn, "response_interrupted", "An incomplete Antigravity response was discarded"));
                    continue;
                }
                if turn_started.is_none() && timestamp.is_finite() {
                    turn_started = Some(timestamp);
                }
                let msg_id = format!("s{idx}");
                if let Some(t) = s.at("thinking").str().map(JsStr::jtrim).filter(|t| !t.is_empty()) {
                    out.push(base.with_uuid(format!("{msg_id}:t")).assistant(&msg_id, meta.model.clone(), thinking_block(t)));
                }
                let done = content.contains(GOAL_DONE);
                let text = content.replace(GOAL_DONE, "");
                let text = text.jtrim();
                if !text.is_empty() {
                    out.push(base.with_uuid(format!("{msg_id}:x")).assistant(&msg_id, meta.model.clone(), text_block(text)));
                }
                let goal_done = if let Some(goal) = meta.goal.as_mut().filter(|g| done && !g.met) {
                    goal.met = true;
                    goal.ts = base.ts.clone();
                    Some(base.with_uuid(format!("{msg_id}:g")).goal(goal.condition.clone(), true, None, None))
                } else { None };
                let tool_calls = s.at("tool_calls").arr().map(Vec::as_slice).unwrap_or_default();
                for (n, tc) in tool_calls.iter().enumerate() {
                    let tc = Some(tc);
                    let id = format!("{msg_id}:{n}");
                    let name = tc.at("name").present().map_or_else(|| "tool".into(), value_string);
                    let mapped = map_agy_tool(&name, tc.at("args").obj().unwrap_or(&Map::new()));
                    out.push(base.with_uuid(&id).assistant(&msg_id, meta.model.clone(), tool_block(&id, &mapped.name, mapped.input.clone())));
                    pending.push_back((id.clone(), mapped.name.clone()));
                    calls.insert(id, mapped);
                }
                if let Some(input) = s.at("input_tokens").num() {
                    // the whole prompt: agy counts the cached part separately from input_tokens
                    meta.stats.context_tokens = Some(Num(input + s.at("cache_read_tokens").num().unwrap_or(0.0)));
                    let at = date::parse(s.at("created_at").str().unwrap_or(""));
                    if !at.is_nan() {
                        meta.stats.context_at = Some(at as u64);
                    }
                }
                let has_calls = match s.at("tool_calls") {
                    Some(Value::Array(a)) => !a.is_empty(),
                    Some(Value::String(t)) => !t.is_empty(),
                    _ => false,
                };
                if !content.jtrim().is_empty() && !has_calls {
                    meta.stats.turns += 1;
                    if s.at("status").str() == Some("DONE") {
                        let ended = date::parse(s.at("inyon_completed_at").str().unwrap_or(""));
                        let duration = turn_started.filter(|start| ended.is_finite() && ended >= *start)
                            .map_or(0.0, |start| ended - start);
                        out.push(base.with_uuid(format!("{msg_id}:end")).turn_end(duration));
                        turn_started = None;
                    }
                }
                if let Some(goal) = goal_done { out.push(goal); }
                continue;
            }
            // notices agy injects for the model (restarts, reminders) are not tool output, but one
            // may say a background task finished
            if s.at("source").str() == Some("SYSTEM") || kind == Some("SYSTEM_MESSAGE") {
                if let Some(sender) = re!(r"(?m)^\[Message\] timestamp=\S+ sender=(\S+) priority=\S+ content=").captures(content) {
                    for (id, condition) in &timers {
                        let fired = id == &sender[1];
                        let canceled = condition.as_deref().is_some_and(|c| c == "any" || c == &sender[1]);
                        if fired || canceled {
                            if let Some(t) = meta.tasks.get_mut(id).filter(|t| t.status == TaskStatus::Running) {
                                t.status = if fired { TaskStatus::Completed } else { TaskStatus::Stopped };
                                t.ended_at = Some(base.ts.clone());
                            }
                        }
                    }
                }
                let done = re!(r#"Task id "([^"]+)" (finished|was cancel(?:l)?ed) with result:\s*([\s\S]*?)\s*(?:Log: \S+\s*)?<\/SYSTEM_MESSAGE>"#).captures(content);
                if let Some(done) = done {
                    if let Some(t) = meta.tasks.get_mut(&done[1]) {
                        let canceled = &done[2] != "finished";
                        let code = re!(r"exited with code (-?\d+)").captures(&done[3]).map(|c| c[1].to_owned());
                        let failed = code.is_some_and(|c| !c.is_empty() && c != "0");
                        t.status = if canceled { TaskStatus::Stopped } else if failed { TaskStatus::Failed } else { TaskStatus::Completed };
                        t.summary = Some(done[3].replace('\r', "").jtrim().slice16(0, Some(400)).to_owned());
                        t.ended_at = Some(base.ts.clone());
                        let level = if failed && !canceled { NoticeLevel::Warn } else { NoticeLevel::Info };
                        out.push(base.notice(level, "task", format!("Background shell \"{}\" {}", t.description, if canceled { "stopped" } else if failed { "failed" } else { "finished" })));
                    }
                }
                continue;
            }
            // anything else answers the oldest tool call still waiting
            let call = pending.pop_front();
            match call {
                Some((id, name)) if !content.is_empty() => {
                    let r = result_text(content);
                    // a command that outlives its wait becomes a background task with a log file
                    if let Some(bg) = re!(r"running as a background task with task id: (\S+)").captures(content) {
                        let task = bg[1].to_owned();
                        let input = calls.get(&id).map(|c| c.input.clone()).unwrap_or(Value::Null);
                        let input = Some(&input);
                        if name == "schedule" && input.at("DurationSeconds").num().is_some() && input.at("CronExpression").str().is_none_or(str::is_empty) {
                            timers.insert(task.clone(), input.at("TimerCondition").str().map(str::to_owned));
                        }
                        let description = input
                            .at("description")
                            .present()
                            .map(value_string)
                            .or_else(|| re!(r"Task Description: (.*)").captures(content).map(|c| c[1].to_owned()))
                            .unwrap_or_else(|| task.clone());
                        meta.tasks.insert(
                            task.clone(),
                            BackgroundTask {
                                id: task.clone(),
                                r#type: if name == "schedule" { TaskType::Other } else { TaskType::Shell },
                                description,
                                command: input.at("command").str().map(str::to_owned),
                                output_file: re!(r"Task logs are available at: file:\/\/(\S+)").captures(content).map(|c| c[1].to_owned()),
                                status: if s.at("inyon_task_completed_at").str().is_some() { TaskStatus::Completed } else { TaskStatus::Running },
                                summary: None,
                                started_at: Some(base.ts.clone()),
                                ended_at: s.at("inyon_task_completed_at").str().map(str::to_owned),
                            },
                        );
                        let short = task.rsplit('/').next().unwrap_or("");
                        let meta = ToolResultMeta { task_id: Some(task.clone()), ..result_meta() };
                        out.push(base.tool_result(&id, false, format!("Running in the background ({short})"), None, Some(meta)));
                        continue;
                    }
                    let is_error = r.error || s.at("status").str() == Some("ERROR");
                    let meta = r.stdout.as_deref().filter(|_| name == "Bash").map(|o| stdout_meta(o.slice16(0, Some(8000))));
                    out.push(base.tool_result(&id, is_error, r.text.slice16(0, Some(8000)), None, meta));
                }
                Some(_) => {}
                None => {
                    if re!(r"error", "i").is_match(&s.at("type").to_js_string()) && !content.jtrim().is_empty() {
                        out.push(base.notice(NoticeLevel::Error, "info", content.jtrim().slice16(0, Some(2000))));
                    }
                }
            }
        }
        numbered(out)
    }
}

fn unix(v: Option<&Value>) -> Option<Num> {
    match v {
        Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()).map(|x| Num(if x > 1e12 { js_round(x / 1000.0) } else { x })),
        Some(Value::String(t)) => {
            let t = date::parse(t);
            (!t.is_nan()).then(|| Num(js_round(t / 1000.0)))
        }
        _ => None,
    }
}

fn bucket(q: Option<&Value>) -> Option<RateWindow> {
    let f = q.at("remaining_fraction").num().filter(|f| f.is_finite())?;
    Some(RateWindow { pct: Num(((1.0 - f) * 100.0).clamp(0.0, 100.0)), resets_at: unix(q.at("reset_time")) })
}

/// "Gemini 3.8 Flash (High)" → "Gemini 3.8 Flash"
pub fn agy_model_name(display: Option<&str>) -> Option<String> {
    display.map(|d| re!(r"\s*\((?:low|medium|high|minimal|xhigh|max|ultra)\)\s*$", "i").replace(d, "").jtrim().to_owned())
}

fn agy_effort(model: &str) -> Option<String> {
    re!(r"(?i)(?:\((minimal|low|medium|high|xhigh|max|ultra)\)|-(minimal|low|medium|high|xhigh|max|ultra))$")
        .captures(model).and_then(|m| m.get(1).or_else(|| m.get(2))).map(|m| m.as_str().to_lowercase())
}

/// Before its first turn agy may leave its native footer empty. Read only the selected
/// model/effort, once per process; the live footer and status payload always take precedence.
pub async fn initial_agy_status(host: &Host, pid: f64) -> Option<AgentStatus> {
    let argv = crate::claude::actions::argv(host, pid).await?;
    let result = host.exec(r#"python3 - <<'PY'
import json, pathlib
try:
    d = json.loads((pathlib.Path.home() / '.gemini/antigravity-cli/settings.json').read_text())
    print(json.dumps({k: d[k] for k in ('model', 'effort') if k in d}))
except (OSError, ValueError):
    print('{}')
PY"#, ExecOptions::timeout(3000)).await.ok()?;
    let settings = json::parse(&result.stdout)?;
    initial_agy_selection(&argv, &settings)
}

fn initial_agy_selection(argv: &[String], settings: &Value) -> Option<AgentStatus> {
    // Resumed sessions and custom settings can select a different model. Wait for
    // native evidence in those cases instead of attributing the global default to them.
    if argv.iter().any(|a| matches!(a.split('=').next().unwrap_or(""), "--settings" | "--resume" | "--conversation" | "-r" | "--continue" | "-c")) {
        return None;
    }
    let flag = |name: &str| argv.iter().enumerate().find_map(|(i, a)| {
        a.strip_prefix(&format!("{name}=")).map(str::to_owned)
            .or_else(|| (a == name).then(|| argv.get(i + 1).cloned()).flatten())
    });
    let model = flag("--model").or_else(|| settings.get("model").and_then(Value::as_str).map(str::to_owned))?;
    if model.trim().is_empty() { return None; }
    let effort = flag("--effort").or_else(|| agy_effort(&model))
        .or_else(|| settings.get("effort").and_then(Value::as_str).map(str::to_owned));
    Some(AgentStatus { model: agy_model_name(Some(&model)), effort, ..empty_status(0.0) })
}

pub fn agy_mode(data: &Value) -> Option<String> {
    let d = Some(data);
    let mode = d.at("cycle_mode").or(d.at("execution_mode")).str()?;
    Some(mode.to_lowercase().replace('_', "-"))
}

/// What `agyStatus` returns: the agent's status and what else agy's status line says.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgyStatus {
    #[serde(flatten)]
    pub status: AgentStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued: Option<Num>,
    pub confirming: bool,
}

/// Live numbers from agy's status line payload (saved per pane by Inyon's wrapper). Ignored when
/// it was written before this process started or names another conversation. `integration` is
/// Some(false) when Inyon's status line is missing from agy's settings.
pub fn agy_status(statuses: &IndexMap<String, AgyStatusPane>, integration: Option<bool>, pane: &str, started_at: f64, conversation: Option<&str>) -> Option<AgyStatus> {
    let st = statuses.get(pane);
    if integration == Some(false) {
        return None;
    }
    let st = st.filter(|st| st.ts >= started_at - 5.0)?;
    let empty = Value::Object(Map::new());
    let data = Some(&st.data).present().unwrap_or(&empty);
    let d = Some(data);
    // an empty conversation id checks nothing, as `conversation &&` doesn't in the TS
    if let (Some(c), true) = (conversation.filter(|c| !c.is_empty()), d.at("conversation_id").truthy()) {
        if d.at("conversation_id").and_then(Value::as_str) != Some(c) {
            return None;
        }
    }
    let cw = d.at("context_window");
    let display = d.at("model").at("display_name").str();
    let model_id = d.at("model").at("id").str();
    // Claude and GPT models draw on the "3p" quota; Gemini models on their own.
    // agy 1.5.23 sometimes reports the catalog label in BOTH model fields. These
    // labels correspond to gemini-pro-orchestrator{,-neon,-argon} in `agy models`.
    // Keep the alias list explicit: an unknown/missing model must not borrow quota.
    let model = format!("{} {}", model_id.unwrap_or(""), display.unwrap_or(""));
    let gemini_orchestrator = [model_id, display].into_iter().flatten()
        .any(|name| re!(r"^Orchestrator\s*\((?:Neon|Carbon|Argon)\)$", "i").is_match(name.trim()));
    let group = if re!(r"claude|gpt", "i").is_match(&model) { Some("3p") }
        else if re!(r"gemini", "i").is_match(&model) || gemini_orchestrator { Some("gemini") } else { None };
    let size = cw.at("context_window_size").num().filter(|x| x.is_finite() && *x > 0.0);
    let used = cw.at("total_input_tokens").num().filter(|x| x.is_finite() && *x >= 0.0);
    let finite = |v: Option<&Value>| v.num().filter(|x| x.is_finite()).map(Num);
    let quota = d.at("quota");
    let status = AgentStatus {
        model: agy_model_name(display.or(model_id)),
        model_id: model_id.map(str::to_owned),
        effort: string_of(d.at("model").at("effort")).filter(|e| !e.is_empty())
            .or_else(|| display.and_then(agy_effort)).or_else(|| d.at("model").at("id").str().and_then(agy_effort)),
        cost_usd: finite(d.at("cost").at("total_cost_usd")),
        duration_ms: finite(d.at("cost").at("total_duration_ms")),
        version: string_of(d.at("version")),
        context_pct: size.and(cw.at("used_percentage").num().filter(|x| x.is_finite() && *x >= 0.0))
            .or_else(|| used.zip(size).map(|(used, size)| used / size * 100.0))
            .map(|pct| Num(pct.clamp(0.0, 100.0))),
        context_used: used.map(Num),
        context_size: size.map(Num),
        five_hour: group.and_then(|group| bucket(quota.at(&format!("{group}-5h")))),
        seven_day: group.and_then(|group| bucket(quota.at(&format!("{group}-weekly")))),
        plan: string_of(d.at("plan_tier")),
        ..empty_status(st.ts * 1000.0)
    };
    Some(AgyStatus {
        status,
        title: d.at("conversation_title").filter(|_| d.at("conversation_title").truthy()).map(value_string),
        state: string_of(d.at("agent_state")),
        mode: agy_mode(data),
        queued: d.at("pending_input_count").num().map(Num),
        confirming: d.at("tool_confirmation_pending").is_true(),
    })
}

#[cfg(test)]
#[path = "antigravity_tests.rs"]
mod tests;
