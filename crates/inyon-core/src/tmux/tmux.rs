//! Port of tmux/tmux.ts and tmux/live.ts: the probe script and what it prints, the pane list,
//! captured screens, and the commands that type into a pane. The pure functions take what a
//! command printed and return what it means, or build the command; the async ones run them on a
//! [`Host`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use indexmap::{IndexMap, IndexSet};
use inyon_protocol::{agents, detect_agent, AgentKind, IntegrationState, MachineKind, MappedBy, PaneInfo, SessionInfo, WindowInfo, AGENT_KINDS};
use serde_json::Value;

use super::machine_kind::machine_kind;
use crate::clock::now_ms;
use crate::hosts::host::{shq, ExecOptions, Host, StreamHandle};
use crate::hosts::http_error::{http, HubError, HubResult};
use crate::js::json::{self, Js};
use crate::js::num::parse_int;
use crate::js::{to_number, JsStr};
use crate::platform::rt::sleep;
use crate::re;

/// Sessions Inyon creates for terminal views; hidden from listings.
pub const VIEW_PREFIX: &str = "inyon-view-";
/// Sessions running an agent's sign-in; hidden too.
pub const LOGIN_PREFIX: &str = "inyon-login-";
/// Every prefix of a session that isn't yours, those from before the rename to Inyon included
pub const HIDDEN_PREFIXES: [&str; 4] = [VIEW_PREFIX, LOGIN_PREFIX, "tether-view-", "tether-login-"];

pub fn hidden_session(name: &str) -> bool {
    HIDDEN_PREFIXES.iter().any(|p| name.starts_with(p))
}

const SEP: char = '\u{1f}';

/// The `-F` format the probe lists panes with, fields joined by U+001F.
pub fn pane_format() -> String {
    [
        "#{session_id}",
        "#{session_name}",
        "#{session_attached}",
        "#{window_id}",
        "#{window_index}",
        "#{window_name}",
        "#{window_active}",
        "#{window_activity}",
        "#{pane_id}",
        "#{pane_index}",
        "#{pane_active}",
        "#{pane_pid}",
        "#{pane_current_command}",
        "#{pane_current_path}",
        "#{pane_title}",
        "#{pane_width}",
        "#{pane_height}",
        "#{pane_dead}",
    ]
    .join("\u{1f}")
}

/// One line of the pane format's output split into its fields. Older tmux (3.4, as on Ubuntu
/// 24.04) writes the separator escaped, as the four characters \037, and a backslash as \; those
/// lines are unescaped first. 3.6 writes them as they are.
pub fn tmux_fields(line: &str) -> Vec<String> {
    let line = if !line.contains(SEP) && line.contains("\\037") {
        re!(r"\\(\\|[0-7]{3})", "g")
            .replace_all(line, |c: &regex::Captures| {
                let e = &c[1];
                if e == "\\" {
                    "\\".to_owned()
                } else {
                    char::from_u32(parse_int(e, 8) as u32).map(String::from).unwrap_or_default()
                }
            })
            .into_owned()
    } else {
        line.to_owned()
    };
    line.split(SEP).map(str::to_owned).collect()
}

#[derive(Debug, Clone, PartialEq)]
struct Proc {
    pid: f64,
    ppid: f64,
    etimes: f64,
    comm: String,
    args: String,
}

/// A line of ~/.inyon/panes/*.json: the hook's last word on a pane.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HookPaneState {
    pub pane: String,
    pub ts: f64,
    /// session_id, transcript_path, cwd, hook_event_name and whatever else the hook sent
    pub data: Value,
    /// the agent that sent it, when it isn't Claude Code (`hook.sh copilot agentStop`)
    pub agent: Option<AgentKind>,
    /// that agent's own name for the event
    pub event: Option<String>,
}

impl HookPaneState {
    /// Whether it came from this kind of agent: a line without a name is Claude Code's.
    pub fn from_agent(&self, kind: AgentKind) -> bool {
        self.agent.unwrap_or(AgentKind::Claude) == kind
    }

    /// The event in Claude Code's words, whichever agent sent it: a prompt (UserPromptSubmit), the
    /// end of a turn (Stop), a question mid-turn (Notification), a session starting or ending.
    pub fn event_name(&self) -> &str {
        let data = Some(&self.data);
        let Some(agent) = self.agent else { return data.at("hook_event_name").str().unwrap_or("") };
        let event = self.event.as_deref().unwrap_or("");
        match (agent, event) {
            // Copilot starts its session on the first prompt, just after userPromptSubmitted (1.0.95),
            // so its sessionStart says nothing about the turn
            (AgentKind::Copilot, "sessionStart") => "",
            (_, "SessionStart") => "SessionStart",
            (_, "SessionEnd" | "sessionEnd") => "SessionEnd",
            (AgentKind::Copilot, "userPromptSubmitted") | (AgentKind::Gemini, "BeforeAgent") | (AgentKind::Antigravity, "PreInvocation") => "UserPromptSubmit",
            (AgentKind::Copilot, "agentStop") | (AgentKind::Gemini, "AfterAgent") | (AgentKind::Antigravity, "Stop") => "Stop",
            // Copilot says it's idle as a notification; an error it can't recover from ends the turn
            (AgentKind::Copilot, "notification") if data.at("notification_type").str() == Some("agent_idle") => "Stop",
            (AgentKind::Copilot, "errorOccurred") if data.at("recoverable").and_then(Value::as_bool) == Some(false) => "Stop",
            (AgentKind::Copilot, "notification" | "permissionRequest") | (AgentKind::Gemini, "Notification") => "Notification",
            _ => "",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentProc {
    pub kind: AgentKind,
    pub pid: f64,
    pub started_at: f64,
    pub cwd: Option<String>,
    pub resume: Option<String>,
    pub args: String,
    /// the pane's own process; equal to pid when the agent was started as the pane command
    pub pane_pid: f64,
    /// the name of the custom agent this process is (Settings › Agents)
    pub custom: Option<String>,
}

/// The last status line payload Claude wrote for a pane, with the account it was written under
/// and the one signed in now.
#[derive(Debug, Clone, PartialEq)]
pub struct StatusPane {
    pub ts: f64,
    pub data: Value,
    pub account: Option<String>,
    pub account_now: Option<String>,
}

/// The background session a Claude Code window moved its conversation to, which the window shows
/// and takes messages for from then on, with that session's transcript.
#[derive(Debug, Clone, PartialEq)]
pub struct ParkedClaude {
    pub session_id: String,
    pub transcript: String,
}

/// Antigravity CLI's last status line payload for a pane.
#[derive(Debug, Clone, PartialEq)]
pub struct AgyStatusPane {
    pub ts: f64,
    pub data: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TmuxProbe {
    Ok,
    NoServer,
    Missing,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProbeResult {
    pub hostname: String,
    pub home: String,
    pub os: String,
    /// unix seconds
    pub now: f64,
    pub latency_ms: f64,
    pub tmux: TmuxProbe,
    /// never Unknown
    pub integration: IntegrationState,
    pub sessions: Vec<SessionInfo>,
    /// pane id → agent process found inside it
    pub agent_procs: IndexMap<String, AgentProc>,
    pub hook_panes: IndexMap<String, HookPaneState>,
    /// pane id → last status line payload (Claude)
    pub status_panes: IndexMap<String, StatusPane>,
    /// Claude account this machine is signed in to now (oauthAccount.accountUuid)
    pub account: Option<String>,
    /// pane id → unix seconds of the last compaction (Claude)
    pub compact_panes: IndexMap<String, f64>,
    pub installed: Vec<AgentKind>,
    /// agents with a saved sign-in on the machine
    pub signed_in: Vec<AgentKind>,
    /// Antigravity CLI: process id → the conversation it has open (from the presence lock it holds)
    pub agy_conversations: IndexMap<i64, String>,
    /// Conversations with agy's unabridged transcript (not its clipped diagnostic log).
    pub agy_full_transcripts: HashSet<String>,
    /// Codex TUI process → active thread, from its held writer lock (not its title).
    pub codex_threads: IndexMap<i64, Vec<String>>,
    /// Antigravity CLI: pane id → last status line payload
    pub agy_status: IndexMap<String, AgyStatusPane>,
    /// Antigravity conversation id → its title
    pub agy_titles: IndexMap<String, String>,
    /// whether Inyon's status line is in Antigravity CLI's settings (None when agy isn't installed)
    pub agy_integration: Option<bool>,
    /// the agents other than Claude Code whose settings run Inyon's hook
    pub hooked: Vec<AgentKind>,
    /// pane id → unix seconds of the last key a person pressed in a tmux client showing it
    pub keys_at: IndexMap<String, f64>,
    /// window id → its size, for each window no person's tmux client is attached to (through any
    /// session holding it, Inyon's own views included)
    pub unwatched: IndexMap<String, (u32, u32)>,
    /// Claude Code process id → the background session its window moved the conversation to
    pub claude_parked: IndexMap<i64, ParkedClaude>,
    pub machine_kind: Option<MachineKind>,
}

#[cfg(any(test, feature = "testing"))]
impl ProbeResult {
    /// A Linux machine named "box" with tmux and nothing else, whose home is `home`: for tests that
    /// need a connected machine without probing one.
    pub fn at_home(home: &str) -> Self {
        ProbeResult {
            hostname: "box".into(),
            home: home.into(),
            os: "Linux".into(),
            now: 0.0,
            latency_ms: 0.0,
            tmux: TmuxProbe::Ok,
            integration: IntegrationState::Missing,
            sessions: vec![],
            agent_procs: IndexMap::new(),
            hook_panes: IndexMap::new(),
            status_panes: IndexMap::new(),
            account: None,
            compact_panes: IndexMap::new(),
            installed: vec![],
            signed_in: vec![],
            agy_conversations: IndexMap::new(),
            agy_full_transcripts: Default::default(),
            codex_threads: IndexMap::new(),
            agy_status: IndexMap::new(),
            agy_titles: IndexMap::new(),
            agy_integration: None,
            hooked: vec![],
            machine_kind: None,
            keys_at: IndexMap::new(),
            unwatched: Default::default(),
            claude_parked: Default::default(),
        }
    }
}

/// `<pid> <folder>` lines → folder per process. Linux adds " (deleted)" once the folder is
/// removed (a worktree cleaned up while the agent runs); the agent's transcripts still name the
/// folder as it was, so drop the mark or the agent can't be matched to its chat.
pub fn proc_cwds(lines: &[String]) -> HashMap<i64, String> {
    let mut cwds = HashMap::new();
    for line in lines {
        let i = line.find(' ');
        let rest = match i {
            Some(i) => &line[i + 1..],
            None => line.as_str(),
        };
        let dir = re!(r" \(deleted\)$").replacen(rest, 1, "");
        if let Some(i) = i.filter(|&i| i > 0) {
            if !dir.is_empty() {
                cwds.insert(to_number(&line[..i]) as i64, dir.into_owned());
            }
        }
    }
    cwds
}

fn num(s: &str) -> f64 {
    to_number(s)
}

/// What `probe()` makes of the probe script's output. `stderr` and `code` only go into the error
/// when the script didn't run to its end.
pub fn parse_probe(stdout: &str, stderr: &str, code: i32, latency_ms: f64) -> Result<ProbeResult, String> {
    if !stdout.lines().any(|line| line == "@@END") {
        let text = if !stderr.is_empty() {
            stderr.to_owned()
        } else if !stdout.is_empty() {
            stdout.to_owned()
        } else {
            format!("exit {code}")
        };
        let lines: Vec<&str> = text.jtrim().split('\n').collect();
        return Err(lines[lines.len().saturating_sub(2)..].join(" "));
    }
    let mut sections: IndexMap<String, Vec<String>> = IndexMap::new();
    let mut cur = String::new();
    let mut res = ProbeResult {
        hostname: String::new(),
        home: String::new(),
        os: String::new(),
        now: crate::clock::now_ms() as f64 / 1000.0,
        latency_ms,
        tmux: TmuxProbe::Ok,
        integration: IntegrationState::Missing,
        sessions: vec![],
        agent_procs: IndexMap::new(),
        hook_panes: IndexMap::new(),
        status_panes: IndexMap::new(),
        account: None,
        compact_panes: IndexMap::new(),
        installed: vec![],
        signed_in: vec![],
        agy_conversations: IndexMap::new(),
        agy_full_transcripts: Default::default(),
        codex_threads: IndexMap::new(),
        agy_status: IndexMap::new(),
        agy_titles: IndexMap::new(),
        agy_integration: None,
        hooked: vec![],
        machine_kind: None,
        keys_at: IndexMap::new(),
        unwatched: IndexMap::new(),
        claude_parked: IndexMap::new(),
    };
    for line in stdout.split('\n') {
        if let Some(v) = line.strip_prefix("@@HOST ") {
            res.hostname = v.jtrim().to_owned();
        } else if let Some(v) = line.strip_prefix("@@HOME ") {
            res.home = v.jtrim().to_owned();
        } else if let Some(v) = line.strip_prefix("@@OS ") {
            // busybox-w32 (inyon on Windows) says Windows_NT
            let os = v.jtrim();
            res.os = if os == "Windows_NT" { "Windows".into() } else { os.to_owned() };
        } else if let Some(v) = line.strip_prefix("@@NOW ") {
            res.now = num(v);
        } else if let Some(v) = line.strip_prefix("@@KIND ") {
            res.machine_kind = machine_kind(v);
        } else if let Some(v) = line.strip_prefix("@@AUTH") {
            let words: Vec<&str> = re!(r"\s+").split(v.jtrim()).collect();
            res.signed_in = AGENT_KINDS.iter().copied().filter(|k| words.contains(&k.as_str())).collect();
        } else if let Some(v) = line.strip_prefix("@@ACCOUNT ") {
            let v = v.jtrim();
            res.account = if v == "-" { None } else { Some(v.to_owned()) };
        } else if let Some(v) = line.strip_prefix("@@AGYINT ") {
            res.agy_integration = Some(v.jtrim() == "installed");
        } else if line == "@@NOSERVER" {
            res.tmux = TmuxProbe::NoServer;
        } else if line == "@@NOTMUX" {
            res.tmux = TmuxProbe::Missing;
        } else if re!(r"^@@[A-Z]+$").is_match(line) {
            cur = line[2..].to_owned();
            sections.insert(cur.clone(), vec![]);
        } else if !cur.is_empty() {
            sections.get_mut(&cur).expect("section").push(line.to_owned());
        }
    }
    let empty = vec![];
    let section = |name: &str| sections.get(name).unwrap_or(&empty);

    // processes
    let mut procs: HashMap<i64, Proc> = HashMap::new();
    let mut children: HashMap<i64, Vec<i64>> = HashMap::new();
    for line in section("PS") {
        let Some(m) = re!(r"^\s*(\d+)\s+(\d+)\s+(\d+)\s+(\S+)\s+(.*)$").captures(line) else { continue };
        // macOS gives the executable's full path
        let comm = m[4].rsplit('/').next().unwrap_or("").to_owned();
        let p = Proc { pid: num(&m[1]), ppid: num(&m[2]), etimes: num(&m[3]), comm, args: m[5].to_owned() };
        children.entry(p.ppid as i64).or_default().push(p.pid as i64);
        procs.insert(p.pid as i64, p);
    }
    let cwds = proc_cwds(section("CWD"));
    // A shell can keep suspended/ background agents beside its current job.
    // PID order is not terminal ownership: use the pane's foreground group,
    // and never descend through a stopped process. Older/Windows probes without
    // job-control metadata keep their existing process-tree discovery.
    let jobs: HashMap<i64, (i64, i64, bool)> = section("PSJOBS").iter().filter_map(|line| {
        let parts: Vec<_> = line.split_whitespace().collect();
        if parts.len() != 4 { return None; }
        Some((parts[0].parse().ok()?, (parts[1].parse().ok()?, parts[2].parse().ok()?,
            parts[3].chars().any(|s| matches!(s, 'T' | 't' | 'Z' | 'X' | 'x')))))
    }).collect();
    let find_agent = |root: i64| -> Option<(&Proc, AgentKind, Option<String>)> {
        let foreground = jobs.get(&root).map(|j| j.1).filter(|group| *group > 0);
        let eligible = |pid: i64| jobs.get(&pid).is_none_or(|j| !j.2 && foreground.is_none_or(|group| j.0 == group));
        let mut queue = VecDeque::from([(root, 0)]);
        while let Some((pid, depth)) = queue.pop_front() {
            if jobs.get(&pid).is_some_and(|j| j.2) { continue; }
            let p = procs.get(&pid).filter(|_| eligible(pid));
            if let Some(p) = p {
                // yours first: `claude --dangerously-skip-permissions` saved as "claude-yolo" is that
                if let Some(c) = crate::agents::custom::detect(&p.comm, &p.args) {
                    // a saved wrapper script stands for the agent it starts, whose process holds the
                    // session (pid, folder, resume flag); the wrapper itself is the fallback
                    let started = children.get(&pid).into_iter().flatten().filter(|c| eligible(**c)).filter_map(|c| procs.get(c)).find_map(|cp| detect_agent(&cp.comm, &cp.args).map(|k| (cp, k)));
                    return Some(match started {
                        Some((cp, kind)) => (cp, kind, Some(c.name)),
                        None => (p, c.like, Some(c.name)),
                    });
                }
                if let Some(kind) = detect_agent(&p.comm, &p.args) {
                    // npm's Codex launcher is a Node shim. Its native child owns
                    // the thread locks; the shim's PID cannot identify a chat.
                    if kind == AgentKind::Codex && matches!(p.comm.as_str(), "node" | "node.exe" | "bun" | "bun.exe") {
                        if let Some(native) = children.get(&pid).into_iter().flatten().filter(|c| eligible(**c)).filter_map(|c| procs.get(c))
                            .find(|cp| {
                                // macOS ps truncates comm to 15 characters even when args
                                // contains the complete executable path.
                                let executable = cp.args.split_whitespace().next().unwrap_or("").rsplit('/').next().unwrap_or("");
                                (matches!(cp.comm.as_str(), "codex" | "codex.exe") || executable == "codex")
                                    && detect_agent(&cp.comm, &cp.args) == Some(kind)
                            }) {
                            return Some((native, kind, None));
                        }
                    }
                    return Some((p, kind, None));
                }
            }
            if depth < 4 {
                for c in children.get(&pid).into_iter().flatten() {
                    queue.push_back((*c, depth + 1));
                }
            }
        }
        None
    };

    // Claude Code's records of its sessions: a window that moved its conversation to the background
    // names that session's job, and the background session (still running) names its transcript
    let mut background: HashMap<String, ParkedClaude> = HashMap::new();
    let mut parked: Vec<(i64, String)> = Vec::new();
    for line in section("CLAUDESESS") {
        let Some((path, record)) = line.split_once('\t') else { continue };
        let Some(v) = json::parse(record) else { continue };
        let v = Some(&v);
        let Some(pid) = v.at("pid").num().map(|p| p as i64) else { continue };
        if let Some(job) = v.at("parkedJobId").str() {
            parked.push((pid, job.to_owned()));
        } else if let (Some("bg"), Some(job), Some(id)) = (v.at("kind").str(), v.at("jobId").str(), v.at("sessionId").str()) {
            if path != "-" && (procs.is_empty() || procs.contains_key(&pid)) {
                background.insert(job.to_owned(), ParkedClaude { session_id: id.to_owned(), transcript: path.to_owned() });
            }
        }
    }
    for (pid, job) in parked {
        if let Some(b) = background.get(&job) {
            res.claude_parked.insert(pid, b.clone());
        }
    }

    let bins: HashSet<&str> = section("BINS").iter().map(|l| l.jtrim()).filter(|l| !l.is_empty()).collect();
    res.installed = AGENT_KINDS.iter().copied().filter(|k| agents()[k].comm.iter().any(|c| bins.contains(c.as_str()))).collect();
    for line in section("STATUS") {
        let Some(m) = re!(r"^(\d+(?:\.\d+)?) (\d+) (\S+) (\S+) (.*)$").captures(line) else { continue };
        let acct = |v: &str| if v == "-" { None } else { Some(v.to_owned()) };
        if let Some(data) = json::parse(&m[5]) {
            res.status_panes.insert(format!("%{}", &m[1]), StatusPane { ts: num(&m[2]), account: acct(&m[3]), account_now: acct(&m[4]), data });
        }
    }
    // A TUI can retain its previous thread for a minute after switching. Keep all
    // owned IDs so the foreground request can disambiguate them without cwd guesses.
    let mut codex_locks: IndexMap<i64, IndexSet<String>> = IndexMap::new();
    for line in section("CODEX") {
        if let Some(m) = re!(r"^(\d+) ([0-9a-f-]{36})$").captures(line.jtrim()) {
            codex_locks.entry(num(&m[1]) as i64).or_default().insert(m[2].to_owned());
        }
    }
    for (pid, ids) in codex_locks {
        if procs.contains_key(&pid) {
            res.codex_threads.insert(pid, ids.into_iter().collect());
        }
    }
    for line in section("AGY") {
        if let Some(m) = re!(r"^\d+ (\d+) .*\/presence\/([0-9a-f-]{36})\.lock$").captures(line) {
            res.agy_conversations.insert(num(&m[1]) as i64, m[2].to_owned());
        }
    }
    for line in section("AGYFULL") {
        if re!(r"^[0-9a-f-]{36}$").is_match(line.jtrim()) {
            res.agy_full_transcripts.insert(line.jtrim().to_owned());
        }
    }
    for line in section("AGYTITLE") {
        if let Some(m) = re!(r"^([0-9a-f-]{36}) (.+)$").captures(line) {
            res.agy_titles.insert(m[1].to_owned(), m[2].jtrim().to_owned());
        }
    }
    for line in section("AGYSTATUS") {
        let Some(m) = re!(r"^(\d+(?:\.\d+)?) (\d+) (.*)$").captures(line) else { continue };
        if let Some(data) = json::parse(&m[3]) {
            res.agy_status.insert(format!("%{}", &m[1]), AgyStatusPane { ts: num(&m[2]), data });
        }
    }
    for line in section("COMPACT") {
        if let Some(m) = re!(r"^(\d+(?:\.\d+)?) (\d+)").captures(line) {
            res.compact_panes.insert(format!("%{}", &m[1]), num(&m[2]));
        }
    }

    let hook = section("HOOK").first().map(|h| h.jtrim());
    res.integration = match hook {
        Some("installed") => IntegrationState::Installed,
        Some("removed") => IntegrationState::Removed,
        Some("outdated") => IntegrationState::Outdated,
        _ => IntegrationState::Missing,
    };
    res.hooked = AGENT_KINDS.iter().copied().filter(|k| section("HOOKED").iter().any(|l| l.jtrim() == k.as_str())).collect();
    for line in section("PANES") {
        if line.is_blank() {
            continue;
        }
        let Some(v) = json::parse(line) else { continue };
        let pane = Some(&v).at("pane");
        if pane.truthy() {
            let pane = pane.to_js_string();
            let state = HookPaneState {
                pane: pane.clone(),
                ts: Some(&v).at("ts").num().unwrap_or(f64::NAN),
                data: Some(&v).at("data").cloned().unwrap_or(Value::Null),
                agent: Some(&v).at("agent").str().and_then(|a| serde_json::from_value(Value::String(a.to_owned())).ok()),
                event: Some(&v).at("event").str().map(str::to_owned),
            };
            res.hook_panes.insert(pane, state);
        }
    }

    // tmux tree
    let mut sessions: IndexMap<String, SessionInfo> = IndexMap::new();
    // every session's windows, hidden ones too
    struct Linked {
        session: String,
        attached: bool,
        window: String,
        size: Option<(u32, u32)>,
    }
    let mut windows: Vec<Linked> = vec![];
    for line in section("TMUX") {
        let f = tmux_fields(line);
        if f.len() < 18 {
            continue;
        }
        let [sid, sname, sattached, wid, widx, wname, wactive, wact, pid, pidx, pactive, ppid, pcmd, pcwd, ptitle, pw, ph, pdead] = std::array::from_fn(|i| f[i].as_str());
        let size = (f.get(18).and_then(|w| w.parse().ok()), f.get(19).and_then(|h| h.parse().ok()));
        windows.push(Linked { session: sid.to_owned(), attached: num(sattached) > 0.0, window: wid.to_owned(), size: size.0.zip(size.1) });
        if hidden_session(sname) {
            continue;
        }
        let s =
            sessions.entry(sid.to_owned()).or_insert_with(|| SessionInfo { id: sid.into(), name: sname.into(), attached: inyon_protocol::Num(num(sattached)), windows: vec![] });
        // windows are keyed by session and window id, and each session holds its own
        let w = match s.windows.iter().position(|w| w.id == wid) {
            Some(i) => &mut s.windows[i],
            None => {
                s.windows.push(WindowInfo {
                    id: wid.into(),
                    index: inyon_protocol::Num(num(widx)),
                    name: wname.into(),
                    active: wactive == "1",
                    activity: inyon_protocol::Num(num(wact)),
                    panes: vec![],
                });
                s.windows.last_mut().expect("window")
            }
        };
        w.panes.push(PaneInfo {
            id: pid.into(),
            index: inyon_protocol::Num(num(pidx)),
            active: pactive == "1",
            command: pcmd.into(),
            cwd: pcwd.into(),
            title: ptitle.into(),
            label: None,
            width: inyon_protocol::Num(num(pw)),
            height: inyon_protocol::Num(num(ph)),
            dead: pdead == "1",
            agent: None,
            companion: None,
        });
        if let Some((cp, kind, custom)) = find_agent(num(ppid) as i64) {
            let resume = re!(r"(?:--resume|-r|resume)[ =]([0-9a-f]{8}-[0-9a-f-]{27})").captures(&cp.args).map(|c| c[1].to_owned());
            let cwd = cwds.get(&(cp.pid as i64)).cloned().unwrap_or_else(|| pcwd.to_owned());
            res.agent_procs.insert(
                pid.to_owned(),
                AgentProc { kind, pid: cp.pid, started_at: res.now - cp.etimes, cwd: Some(cwd), resume, args: cp.args.clone(), pane_pid: num(ppid), custom },
            );
        }
    }
    // the "attached" count shouldn't include Inyon's own control-mode clients
    let mut people: HashMap<&str, u32> = HashMap::new();
    for line in section("CLIENTS") {
        let mut parts = line.jtrim().split(' ');
        let (sid, control) = (parts.next().unwrap_or(""), parts.next());
        if !sid.is_empty() && control == Some("0") {
            *people.entry(sid).or_default() += 1;
            // the client's last key and the pane it shows (psmux answers without them)
            if let (Some(at), Some(pane)) = (parts.next().map(num).filter(|t| *t > 0.0), parts.next().filter(|p| p.starts_with('%'))) {
                let t = res.keys_at.entry(pane.to_owned()).or_insert(at);
                *t = t.max(at);
            }
        }
    }
    if sections.contains_key("CLIENTS") {
        for s in sessions.values_mut() {
            s.attached = inyon_protocol::Num(f64::from(people.get(s.id.as_str()).copied().unwrap_or(0)));
        }
    }
    // a window shows in every session that links it, and any one with a person attached sizes it
    let watched: HashSet<&str> =
        windows.iter().filter(|l| if sections.contains_key("CLIENTS") { people.contains_key(l.session.as_str()) } else { l.attached }).map(|l| l.window.as_str()).collect();
    for l in &windows {
        if let Some(size) = l.size.filter(|_| !watched.contains(l.window.as_str())) {
            res.unwatched.insert(l.window.clone(), size);
        }
    }
    // the hook's last word from a window whose conversation went to the background is about the
    // conversation it left, until the background session's own events reach it
    for (pane, ap) in &res.agent_procs {
        let Some(b) = res.claude_parked.get(&(ap.pid as i64)) else { continue };
        if res.hook_panes.get(pane).is_some_and(|h| Some(&h.data).at("session_id").str() != Some(b.session_id.as_str())) {
            res.hook_panes.shift_remove(pane);
        }
    }
    res.sessions = sessions.into_values().collect();
    Ok(res)
}

/// The command `capturePanes` runs: each pane's visible screen, with styling, in one round trip.
pub fn capture_command(pane_ids: &[String]) -> Option<String> {
    if pane_ids.is_empty() {
        return None;
    }
    Some(pane_ids.iter().map(|p| format!("echo {}; tmux capture-pane -p -e -t {} 2>/dev/null", shq(&format!("@@CAP {p}")), shq(p))).collect::<Vec<_>>().join("; "))
}

/// What `capturePanes` makes of that command's output: pane id → its rows.
pub fn parse_captures(stdout: &str) -> IndexMap<String, Vec<String>> {
    let mut out: IndexMap<String, Vec<String>> = IndexMap::new();
    let mut cursors = HashMap::new();
    let mut cur: Option<String> = None;
    for line in stdout.split('\n') {
        if let Some(p) = line.strip_prefix("@@CAP ") {
            let (p, x) = p.split_once(" cursor=").map_or((p, None), |(id, x)| (id, x.parse::<usize>().ok()));
            if let Some(x) = x { cursors.insert(p.to_owned(), x); }
            out.insert(p.to_owned(), vec![]);
            cur = Some(p.to_owned());
        } else if let Some(c) = &cur {
            out.get_mut(c).expect("pane").push(line.to_owned());
        }
    }
    for (pane, x) in cursors {
        if let Some(rows) = out.get_mut(&pane) {
            crate::agents::codex::select_split_column(rows, x);
        }
    }
    out
}

/// Pastes what comes in on stdin into a pane as one bracketed paste. The text goes through a
/// file, since psmux's load-buffer only reads a path, not "-". psmux also runs a server per
/// session and buffers live in one server, so on Windows the buffer is loaded into the pane's own
/// session (the -t before the command, which psmux takes for any command); otherwise paste-buffer
/// can't find it.
pub fn paste_command(buffer: &str, pane: &str) -> String {
    through_buffer(buffer, pane, "-p ")
}

/// Types what comes in on stdin into a pane as keys would, through a buffer as a paste does but
/// without the paste markers. Text never goes on a command line: another user on the machine can
/// read every process's arguments (/proc/*/cmdline), and this is how messages, drafts and API keys
/// typed into a sign-in reach the pane.
pub fn type_command(buffer: &str, pane: &str) -> String {
    through_buffer(buffer, pane, "")
}

fn through_buffer(buffer: &str, pane: &str, flags: &str) -> String {
    let b = shq(buffer);
    let t = r#"${s:+-t "$s"}"#;
    let p = shq(pane);
    // the trap deletes the file (it holds what was pasted) even when the connection drops half way;
    // once it's gone f is emptied, so the trap doesn't start a second rm (each start costs on Windows)
    format!(
        r#"umask 077; f=$(mktemp) && trap '[ -z "$f" ] || rm -f "$f"' EXIT HUP INT TERM && {{ s=; [ "$OS" = Windows_NT ] && s={p}; cat > "$f" && tmux {t} load-buffer -b {b} "$f" && tmux paste-buffer -d {flags}-b {b} -t {p}; r=$?; rm -f "$f"; f=; [ $r = 0 ] || tmux {t} delete-buffer -b {b} 2>/dev/null; [ $r = 0 ]; }}"#
    )
}

/// Text for a bracketed paste: line ends made \n, and no paste markers of its own. tmux doesn't
/// filter what it pastes, so an end marker inside would close the paste early and the rest would
/// arrive as typed keys (Ctrl-U, !, Enter). Removed until none is left, so halves can't join up.
pub fn paste_text(text: &str) -> String {
    let mut s = re!(r"\r\n?", "g").replace_all(text, "\n").into_owned();
    loop {
        let next = re!(r"(?:\x1b\[|\x9b)20[01]~", "g").replace_all(&s, "").into_owned();
        if next == s {
            return s;
        }
        s = next;
    }
}

/// How `typeText` gets text into a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeText {
    /// one bracketed paste: run `command` with `input` on stdin, then Enter after 150 ms if `submit`
    Paste { command: String, input: String, submit: bool },
    /// typed through a buffer: run `command` with `input` on stdin; the Enter (if any) is in it
    Keys { command: String, input: String },
    /// nothing to type
    Nothing,
}

/// Types text into a pane exactly as a person would; newlines become Ctrl+J (newline without
/// submitting). With `submit`, Enter follows after a short pause, all in one round trip. Long or
/// multi-line text is one paste through `buffer` (`inyon-<uuid>` in the hub).
pub fn type_text(pane: &str, text: &str, submit: bool, buffer: &str) -> TypeText {
    let normal = re!(r"\r\n?", "g").replace_all(text, "\n").into_owned();
    if text.len16() > 800 || re!(r"[\t\r\n]").is_match(text) {
        // Deliver one bracketed paste instead of a burst of individual key events. The CLI can
        // preserve long/multiline text atomically and display its own collapsed paste preview.
        return TypeText::Paste { command: paste_command(buffer, pane), input: paste_text(text), submit };
    }
    // one line from here on (a line end makes it a paste)
    let mut command = String::new();
    if !normal.is_empty() {
        command = type_command(buffer, pane);
    }
    if submit {
        let enter = format!("sleep 0.12 && tmux send-keys -t {} Enter", shq(pane));
        command = if command.is_empty() { enter } else { format!("{command} && {enter}") };
    }
    if command.is_empty() {
        TypeText::Nothing
    } else {
        TypeText::Keys { command, input: normal }
    }
}

/// letters, the named keys, function keys, and Ctrl/Alt chords (OpenCode's bindings can be
/// remapped to those)
pub fn key_allowed(key: &str) -> bool {
    re!(r"^([A-Za-z0-9]|Enter|Escape|Tab|BTab|Up|Down|Left|Right|S-Left|S-Right|Space|BSpace|Home|End|PageUp|PageDown|F[1-9]|F1[0-2]|(C-|M-|C-M-)[A-Za-z0-9])$").is_match(key)
}

/// The command `sendKeys` runs, or the error it throws for a key that isn't allowed.
pub fn send_keys_command(pane: &str, keys: &[&str]) -> Result<String, String> {
    if let Some(k) = keys.iter().find(|k| !key_allowed(k)) {
        return Err(format!("key not allowed: {k}"));
    }
    Ok(keys.iter().map(|k| format!("tmux send-keys -t {} {k}", shq(pane))).collect::<Vec<_>>().join(" && "))
}

/// The folder under ~/.claude/projects where Claude keeps a working folder's transcripts.
pub fn claude_slug(cwd: &str) -> String {
    // per UTF-16 unit, as the TS regex replaces each one
    cwd.chars().flat_map(|c| std::iter::repeat_n(if c.is_ascii_alphanumeric() { c } else { '-' }, if c.is_ascii_alphanumeric() { 1 } else { c.len_utf16() })).collect()
}

/// A Claude process as `guessTranscript` sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptProc<'a> {
    pub pid: u32,
    pub cwd: Option<&'a str>,
    pub started_at: f64,
    pub resume: Option<&'a str>,
}

/// The folder `guessTranscript` looks in and the command that lists its newest transcripts, or
/// None for a process without a folder.
pub fn guess_transcript_command(home: &str, proc: &TranscriptProc) -> Option<(String, String)> {
    let dir = format!("{home}/.claude/projects/{}", claude_slug(proc.cwd?));
    let cmd = format!(r#"cd {} 2>/dev/null && for f in $(ls -t *.jsonl 2>/dev/null | head -5); do echo "$(stat -c %Y "$f" 2>/dev/null || stat -f %m "$f") $f"; done"#, shq(&dir));
    Some((dir, cmd))
}

/// Best guess at a Claude process's transcript without hooks, from what that command printed:
/// the session it was resumed with, or the newest transcript in its project folder written since
/// the process started. A brand-new session has no transcript until its first message, so older
/// files are never picked.
pub fn guess_transcript(stdout: &str, dir: &str, proc: &TranscriptProc) -> Option<String> {
    let files: Vec<(f64, &str)> = stdout
        .jtrim()
        .split('\n')
        .filter(|l| !l.is_empty())
        .map(|l| match l.find(' ') {
            Some(i) => (to_number(&l[..i]), &l[i + 1..]),
            // `l.slice(0, -1)` and the whole line, as indexOf's -1 makes them
            None => (to_number(l.to16(-1)), l),
        })
        .collect();
    if let Some(resume) = proc.resume {
        let hit = files.iter().any(|f| f.1 == format!("{resume}.jsonl"));
        if hit || files.is_empty() {
            return Some(format!("{dir}/{resume}.jsonl"));
        }
    }
    match files.iter().find(|f| f.0 >= proc.started_at - 2.0) {
        Some(f) => Some(format!("{dir}/{}", f.1)),
        None => proc.resume.map(|r| format!("{dir}/{r}.jsonl")),
    }
}

// The shell the probe runs, byte for byte the TS's (fixtures/expected/scripts.json checks it).

/// Prints whether Claude's integration is installed, missing, removed from settings or outdated.
pub const HOOK_STATE_SH: &str = r#"t="$HOME/.inyon"
s="$HOME/.claude/settings.json"
current() { v=$(sed -n 's/^# inyon-integration \([0-9][0-9]*\)$/\1/p' "$1" 2>/dev/null | head -n 1); [ -n "$v" ] && [ "$v" -ge 10 ]; }
if [ ! -x "$t/hook.sh" ] || [ ! -x "$t/statusline.sh" ]; then echo missing
# settings from before the rename to Inyon still name ~/.tether: outdated, so they're rewritten
elif grep -q 'tether/hook.sh' "$s" 2>/dev/null || grep -q 'tether/statusline.sh' "$s" 2>/dev/null; then echo outdated
elif ! grep -q 'inyon/statusline.sh' "$s" 2>/dev/null || ! grep -q 'inyon/hook.sh' "$s" 2>/dev/null; then echo removed
elif current "$t/hook.sh" && current "$t/statusline.sh"; then echo installed
else echo outdated; fi"#;
/// What every poll runs on a machine: its tmux sessions and panes, the agents running in them, and
/// what Inyon's hooks and status lines wrote since.
pub const PROBE: &str = r#"
export PATH="$HOME/.local/bin:$HOME/bin:$HOME/.npm-global/bin:$HOME/.bun/bin:$HOME/.cargo/bin:$HOME/.opencode/bin:$HOME/.grok/bin:$HOME/.kimi-code/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
for d in "$HOME"/.nvm/versions/node/*/bin "$HOME"/.local/share/pnpm; do [ -d "$d" ] && PATH="$PATH:$d"; done
echo "@@HOST $(hostname)"
echo "@@HOME $HOME"
echo "@@OS $(uname -s)"
echo "@@NOW $(date +%s)"
if [ -d "$HOME/.tether" ] && [ ! -L "$HOME/.tether" ] && [ ! -e "$HOME/.inyon" ]; then mv "$HOME/.tether" "$HOME/.inyon" && { [ -e "$HOME/.tether" ] || ln -s "$HOME/.inyon" "$HOME/.tether"; }; fi

k="$HOME/.inyon/machine-kind"
if [ ! -s "$k" ] || [ -n "$(find "$k" -mmin +1440 2>/dev/null)" ]; then
  mkdir -p "$HOME/.inyon" 2>/dev/null
  os=$(uname -s); ct=; hc=; vt=; g=0; b=0; md=; pt=
  case "$os" in
  Linux)
    ct=$(cat /sys/class/dmi/id/chassis_type 2>/dev/null)
    hc=$(hostnamectl chassis 2>/dev/null || hostnamectl status 2>/dev/null | sed -n 's/^ *Chassis: *\([a-z-]*\).*/\1/p')
    vt=$(systemd-detect-virt 2>/dev/null)
    [ -z "$vt" ] && [ -f /.dockerenv ] && vt=docker
    { [ -n "$DISPLAY$WAYLAND_DISPLAY" ] || ls /tmp/.X11-unix/X* /run/user/*/wayland-* >/dev/null 2>&1 || pgrep -x 'Xorg|Xwayland|gnome-shell|plasmashell|kwin_wayland|sway|Hyprland|weston|xfwm4|cinnamon' >/dev/null 2>&1; } && g=1
    for f in /sys/class/power_supply/*/type; do [ "$(cat "$f" 2>/dev/null)" = Battery ] && b=1; done
    md=$(cat /sys/class/dmi/id/product_name 2>/dev/null) ;;
  Darwin)
    g=1
    pmset -g batt 2>/dev/null | grep -q InternalBattery && b=1
    md=$(sysctl -n hw.model 2>/dev/null) ;;
  Windows_NT|MINGW*|MSYS*|CYGWIN*)
    os=Windows; g=1
    w=$(powershell.exe -NoProfile -NonInteractive -Command '$e = Get-CimInstance Win32_SystemEnclosure; $c = Get-CimInstance Win32_ComputerSystem; $o = Get-CimInstance Win32_OperatingSystem; ($e.ChassisTypes -join ",") + "|" + @(Get-CimInstance Win32_Battery).Count + "|" + $c.Model + "|" + $o.ProductType' 2>/dev/null | tr -d '\r' | tail -n 1)
    ct=$(echo "$w" | cut -d '|' -f 1); b=$(echo "$w" | cut -d '|' -f 2); md=$(echo "$w" | cut -d '|' -f 3); pt=$(echo "$w" | cut -d '|' -f 4) ;;
  *) g=1 ;;
  esac
  printf '%s|%s|%s|%s|%s|%s|%s|%s\n' "$os" "$ct" "$hc" "$vt" "$g" "${b:-0}" "$(echo "$md" | tr -d '|')" "$pt" > "$k"
fi
echo "@@KIND $(head -n 1 "$k" 2>/dev/null)"

echo "@@BINS"
for b in claude codex opencode copilot gemini agy cursor-agent grok pi amp goose hermes kimi kiro-cli kiro-cli-chat qwen qodercli qoder codebuddy devin; do command -v "$b" >/dev/null 2>&1 && echo "$b"; done
if command -v tmux >/dev/null 2>&1; then
  echo "@@TMUX"
  inyon_panes=$(tmux list-panes -a -F '#{session_id}#{session_name}#{session_attached}#{window_id}#{window_index}#{window_name}#{window_active}#{window_activity}#{pane_id}#{pane_index}#{pane_active}#{pane_pid}#{pane_current_command}#{pane_current_path}#{pane_title}#{pane_width}#{pane_height}#{pane_dead}#{window_width}#{window_height}' 2>/dev/null) && printf '%s\n' "$inyon_panes" || echo "@@NOSERVER"
else
  echo "@@NOTMUX"
fi
echo "@@CLIENTS"
tmux list-clients -F '#{session_id} #{client_control_mode} #{client_activity} #{pane_id}' 2>/dev/null
echo "@@PS"
# Only pane descendants need command lines. Unrelated processes (including this
# large SSH probe command and desktop apps) need only a PID for liveness checks.
# Keep five generations: find_agent searches four, then checks a wrapper child.
inyon_roots=$(printf '%s\n' "$inyon_panes" | awk -F '\037' 'index($0, "\037") == 0 { gsub(/\\\\/, "_"); gsub(/\\037/, "\037") } {print $12}' | tr '\n' ' ')
# etimes (seconds) is Linux procps; elsewhere (macOS, BusyBox) etime is [[dd-]hh:]mm:ss
{ ps -e -o pid=,ppid=,etimes=,comm=,args= 2>/dev/null || ps -A -o pid=,ppid=,etime=,comm=,args= 2>/dev/null | awk '{
  n = split($3, t, /[-:]/); d = 0; h = 0
  if ($3 ~ /-/) { d = t[1]; h = t[2]; m = t[3]; s = t[4] } else if (n == 3) { h = t[1]; m = t[2]; s = t[3] } else { m = t[1]; s = t[2] }
  $3 = d * 86400 + h * 3600 + m * 60 + s; print }'; } | awk -v roots="$inyon_roots" '
  BEGIN { n = split(roots, ids, /[[:space:]]+/); for (i = 1; i <= n; i++) if (ids[i] ~ /^[0-9]+$/) keep[ids[i]] = 1 }
  $1 ~ /^[0-9]+$/ && $2 ~ /^[0-9]+$/ && $3 ~ /^[0-9]+$/ && NF >= 5 {
    order[++count] = $1; parent[$1] = $2; row[$1] = $0
  }
  END {
    for (i = 1; i <= count; i++) {
      pid = order[i]; ancestor = pid; full = 0
      for (depth = 0; depth <= 5; depth++) {
        if (ancestor in keep) { full = 1; break }
        if (!(ancestor in parent) || parent[ancestor] == ancestor) break
        ancestor = parent[ancestor]
      }
      if (full) print row[pid]; else print pid, 0, 0, "-", "-"
    }
  }'
echo "@@CWD"
# no /proc on macOS: lsof knows the working directory there
agent_pids=$(pgrep -f 'claude|codex|opencode|gemini|command-?code|agy' 2>/dev/null)
if [ -d /proc/self/fd ]; then
  for p in $agent_pids; do
    c=$(readlink /proc/$p/cwd 2>/dev/null) && echo "$p $c"
  done
elif [ -n "$agent_pids" ]; then
  # One kernel snapshot for all agent directories. Preserve spaces in paths.
  lsof -nP -a -p "$(printf '%s' "$agent_pids" | tr '\n' ',')" -d cwd -Fn 2>/dev/null | awk '
    /^p[0-9]+$/ { pid=substr($0,2) }
    /^n\// && pid { print pid, substr($0,2); pid="" }'
fi
echo "@@PSJOBS"
# Job-control evidence is additive: unsupported ps implementations keep the
# existing probe format. Send only pane trees, not a second full process list.
case "$(uname -s)" in Linux|Darwin)
  ps -e -o pid=,ppid=,pgid=,tpgid=,stat= 2>/dev/null | awk -v roots="$inyon_roots" '
    BEGIN { n=split(roots, ids, /[[:space:]]+/); for(i=1;i<=n;i++) if(ids[i] ~ /^[0-9]+$/) keep[ids[i]]=1 }
    NF == 5 { order[++count]=$1; parent[$1]=$2; row[$1]=$1 " " $3 " " $4 " " $5 }
    END { for(i=1;i<=count;i++) { pid=order[i]; ancestor=pid;
      for(depth=0;depth<=5;depth++) {
        if(ancestor in keep) { print row[pid]; break }
        if(!(ancestor in parent) || parent[ancestor]==ancestor) break
        ancestor=parent[ancestor]
      }
    } }'
;; esac
echo "@@CODEX"
# Codex 0.166's TUI holds the active thread's writer lock across fork/rewind/resume.
# Windows supplies the same mapping using Restart Manager's read-only owner query.
if [ "${INYON_CODEX_THREADS+x}" = x ]; then
  printf '%s\n' "$INYON_CODEX_THREADS"
else
  codex_pids=$(pgrep -f codex 2>/dev/null)
  if [ -d /proc/self/fd ]; then
    # GNU readlink handles all descriptors in one process per PID.
    if [ "$(readlink /proc/self/exe /proc/self/exe 2>/dev/null | awk 'END {print NR}')" = 2 ]; then
      for p in $codex_pids; do
        readlink /proc/$p/fd/* 2>/dev/null | awk -v pid="$p" '
          /\/thread-writer-locks\/[0-9a-f-]+\.lock$/ { sub(/^.*\//,""); sub(/\.lock$/,""); print pid, $0 }'
      done
    else
      for p in $codex_pids; do
        for fd in /proc/$p/fd/*; do
          l=$(readlink "$fd" 2>/dev/null)
          case "$l" in */thread-writer-locks/*.lock) echo "$p $(basename "$l" .lock)";; esac
        done
      done
    fi
  elif [ -n "$codex_pids" ]; then
    # Only local file names matter. DNS/service lookups can stall the whole probe.
    lsof -nP -a -p "$(printf '%s' "$codex_pids" | tr '\n' ',')" -Fn 2>/dev/null | awk '
      /^p[0-9]+$/ { p=substr($0,2) }
      /^n.*\/thread-writer-locks\/.*\.lock$/ { n=$0; sub(/^.*\//,"",n); sub(/\.lock$/,"",n); print p, n }'
  fi
fi
echo "@@AGY"
# each Antigravity CLI holds ~/.gemini/antigravity-cli/presence/<conversation>.lock open; the newest fd wins
agy_ids=""
agy_pids=$(pgrep -x agy 2>/dev/null)
if [ -d /proc/self/fd ]; then
  # Scan all descriptors in one process. Keep numeric fd order even
  # when descriptors disappear during the scan. BusyBox lacks -printf.
  agy_find=
  if [ -n "$agy_pids" ] && find /proc/self/fd -maxdepth 0 -printf '' >/dev/null 2>&1; then agy_find=1; fi
  for p in $agy_pids; do
    if [ -n "$agy_find" ]; then
      l=$(find "/proc/$p/fd" -maxdepth 1 -type l -lname '*/antigravity-cli/presence/*.lock' -printf "%f $p %l\n" 2>/dev/null | sort -n | tail -n 1)
    else
      l=$(for fd in /proc/$p/fd/*; do l=$(readlink "$fd" 2>/dev/null); case "$l" in (*/antigravity-cli/presence/*.lock) echo "${fd##*/} $p $l";; esac; done | sort -n | tail -n 1)
    fi
    [ -n "$l" ] && echo "$l" && agy_ids="$agy_ids $(basename "${l##* }" .lock)"
  done
elif [ -n "$agy_pids" ]; then
  locks=$(lsof -nP -a -p "$(printf '%s' "$agy_pids" | tr '\n' ',')" -Fn 2>/dev/null | awk '
    /^p[0-9]+$/ { pid=substr($0,2) }
    /^n.*\/antigravity-cli\/presence\/[0-9a-f-]+\.lock$/ && pid { lock[pid]=substr($0,2) }
    END { for (pid in lock) print 0, pid, lock[pid] }')
  if [ -n "$locks" ]; then
    printf '%s\n' "$locks"
    agy_ids=$(printf '%s\n' "$locks" | sed 's|.*/||;s/\.lock$//' | tr '\n' ' ')
  fi
fi
echo "@@AGYFULL"
# Prefer complete records, discovered with the existing probe (no extra SSH call).
# Re-check on every probe so a new full transcript replaces an older clipped log.
for id in $agy_ids; do case "$id" in *[!0-9a-f-]*) continue;; esac
  [ -f "$HOME/.gemini/antigravity-cli/brain/$id/.system_generated/logs/transcript_full.jsonl" ] && echo "$id"
done
echo "@@AGYTITLE"
# titles agy gives its conversations (shown in its /resume list)
if [ -n "$agy_ids" ] && command -v sqlite3 >/dev/null 2>&1; then
  for id in $agy_ids; do case "$id" in *[!0-9a-f-]*) continue;; esac
    echo "$id $(sqlite3 -readonly "$HOME/.gemini/antigravity-cli/conversation_summaries.db" "select title from conversation_summaries where conversation_id='$id'" 2>/dev/null | head -n 1)"
  done
fi
echo "@@AGYSTATUS"
# status files of panes that closed over an hour ago only pile up
live=" $(printf '%s\n' "$inyon_panes" | awk -F '\037' 'index($0, "\037") == 0 { gsub(/\\\\/, "_"); gsub(/\\037/, "\037") } {print $9}' | tr -d '%' | tr '\n' ' ') "
for f in $(find "$HOME/.inyon/status" "$HOME/.inyon/panes" "$HOME/.inyon/agy-status" -maxdepth 1 -type f -mmin +60 2>/dev/null); do
  n=${f##*/}; n=${n%.*}
  case "$n" in ''|*[!0-9.]*) continue;; esac
  case "$live" in *" $n "*) ;; *) rm -f "$f";; esac
done
# printf preserves JSON escapes (including multiline subagent descriptions).
for f in "$HOME"/.inyon/agy-status/*.json; do [ -f "$f" ] && printf '%s %s %s\n' "$(basename "$f" .json)" "$(stat -c %Y "$f" 2>/dev/null || stat -f %m "$f")" "$(cat "$f")"; done 2>/dev/null
if command -v agy >/dev/null 2>&1; then
  if grep -q 'inyon/agy-statusline.sh' "$HOME/.gemini/antigravity-cli/settings.json" 2>/dev/null && { current() { v=$(sed -n 's/^# inyon-integration \([0-9][0-9]*\)$/\1/p' "$1" 2>/dev/null | head -n 1); [ -n "$v" ] && [ "$v" -ge 10 ]; }; current "$HOME/.inyon/agy-statusline.sh"; }; then echo "@@AGYINT installed"; else echo "@@AGYINT missing"; fi
fi
# the agents other than Claude Code whose settings run Inyon's hook
echo "@@HOOKED"
grep -qs 'inyon/hook.sh copilot' "${COPILOT_HOME:-$HOME/.copilot}/hooks/inyon.json" && echo copilot
grep -qs 'inyon/hook.sh gemini' "$HOME/.gemini/settings.json" && echo gemini
grep -qs 'inyon/hook.sh antigravity' "$HOME/.gemini/config/hooks.json" && echo antigravity
echo "@@HOOK"
t="$HOME/.inyon"
s="$HOME/.claude/settings.json"
current() { v=$(sed -n 's/^# inyon-integration \([0-9][0-9]*\)$/\1/p' "$1" 2>/dev/null | head -n 1); [ -n "$v" ] && [ "$v" -ge 10 ]; }
if [ ! -x "$t/hook.sh" ] || [ ! -x "$t/statusline.sh" ]; then echo missing
# settings from before the rename to Inyon still name ~/.tether: outdated, so they're rewritten
elif grep -q 'tether/hook.sh' "$s" 2>/dev/null || grep -q 'tether/statusline.sh' "$s" 2>/dev/null; then echo outdated
elif ! grep -q 'inyon/statusline.sh' "$s" 2>/dev/null || ! grep -q 'inyon/hook.sh' "$s" 2>/dev/null; then echo removed
elif current "$t/hook.sh" && current "$t/statusline.sh"; then echo installed
else echo outdated; fi
t="$HOME/.inyon"
echo "@@AUTH $(printf '%s' "$({ [ -s "${CLAUDE_CONFIG_DIR:-$HOME/.claude}"/.credentials.json ] || grep -q '"oauthAccount"' "${CLAUDE_CONFIG_DIR:-$HOME}/.claude.json" 2>/dev/null; } && printf 'claude ')$({ [ -e "$HOME"/.codex/auth.json ]; } && printf 'codex ')$({ [ -e "$HOME"/.local/share/opencode/auth.json ] || [ -e "$HOME/.local/share/opencode/opencode.db" ]; } && printf 'opencode ')$({ if [ -f "$HOME/.inyon/.copilot-signed-in" ] && [ -z "$(find "$HOME/.inyon/.copilot-signed-in" -mmin +5 2>/dev/null)" ] && [ ! "$HOME/.copilot/config.json" -nt "$HOME/.inyon/.copilot-signed-in" ]; then [ "$(cat "$HOME/.inyon/.copilot-signed-in")" = 1 ]; elif node -e '
const {spawn}=require('\''node:child_process'\'');
const p=spawn('\''copilot'\'',['\''--headless'\'','\''--stdio'\'','\''--no-auto-update'\''],{stdio:['\''pipe'\'','\''pipe'\'','\''ignore'\'']});
let buffer=Buffer.alloc(0),done=false;
const timer=setTimeout(()=>finish('\''Copilot model discovery timed out'\''),18000);
function finish(error,value){if(done)return;done=true;clearTimeout(timer);p.kill();if(error){console.error(error);process.exitCode=1;}else console.log(JSON.stringify(value));}
function send(id,method){const body=Buffer.from(JSON.stringify({jsonrpc:'\''2.0'\'',id,method,params:{}}));p.stdin.write('\''Content-Length: '\''+body.length+'\''\r\n\r\n'\'');p.stdin.write(body);}
p.on('\''error'\'',()=>finish('\''Copilot CLI is not installed or could not start'\''));
p.on('\''exit'\'',()=>{if(!done)finish('\''Copilot model service exited before returning its catalog'\'')});
p.stdout.on('\''data'\'',chunk=>{buffer=Buffer.concat([buffer,chunk]);while(true){const end=buffer.indexOf('\''\r\n\r\n'\'');if(end<0)return;const length=Number(buffer.subarray(0,end).toString().match(/Content-Length:\s*(\d+)/i)?.[1]);if(!Number.isSafeInteger(length)||length<0||length>10000000)return finish('\''Invalid Copilot response'\'');if(buffer.length<end+4+length)return;let response;try{response=JSON.parse(buffer.subarray(end+4,end+4+length).toString())}catch{return finish('\''Invalid Copilot response'\'')};buffer=buffer.subarray(end+4+length);if(response.id===1){if(response.error)return finish('\''Copilot connection failed'\'');send(2,'\''auth.getStatus'\'')}else if(response.id===2){if(response.error)return finish('\''Copilot catalog unavailable; check CLI sign-in'\'');finish(response.result?.isAuthenticated ? null : '\''Copilot is not signed in'\'',null)}}});
p.stdin.on('\''error'\'',()=>finish('\''Copilot model service disconnected'\''));
send(1,'\''connect'\'');
' >/dev/null 2>&1; then mkdir -p "$HOME/.inyon" && echo 1 > "$HOME/.inyon/.copilot-signed-in"; else mkdir -p "$HOME/.inyon" && echo 0 > "$HOME/.inyon/.copilot-signed-in"; false; fi; } && printf 'copilot ')$({ [ -s "$HOME"/.gemini/oauth_creds.json ] || [ -s "$HOME"/.gemini/google_accounts.json ] || grep -qs GEMINI_API_KEY "$HOME/.gemini/.env"; } && printf 'gemini ')$({ [ -s "$HOME"/.gemini/antigravity-cli/antigravity-oauth-token ] || grep -qs '"modelProvider"' "$HOME/.gemini/antigravity-cli/settings.json" || { [ "$(uname -s)" = Darwin ] && (security find-generic-password -s gemini -a antigravity-unified >/dev/null 2>&1 || security find-generic-password -s gemini -a antigravity >/dev/null 2>&1); }; } && printf 'antigravity ')$({ [ -e "$HOME"/.config/cursor/auth.json ]; } && printf 'cursor ')$({ [ -e "$HOME"/.grok/auth.json ]; } && printf 'grok ')$({ [ -e "$HOME"/.pi/agent/auth.json ]; } && printf 'pi ')$({ [ -e "$HOME"/.local/share/amp/secrets.json ]; } && printf 'amp ')$({ [ -e "$HOME"/.config/goose/config.yaml ]; } && printf 'goose ')$({ [ -e "$HOME"/.hermes/auth.json ] || [ -e "$HOME"/.hermes/.env ]; } && printf 'hermes ')$({ [ -e "$HOME"/.kimi-code/credentials/kimi-code.json ]; } && printf 'kimi ')$({ [ -e "$HOME"/.local/share/kiro-cli/data.sqlite3 ]; } && printf 'kiro ')$({ grep -qs '"selectedType"' "$HOME"/.qwen/settings.json; } && printf 'qwen ')$({ [ -e "$HOME"/.qoder/.auth/user ]; } && printf 'qoder ')$({ [ -e "$HOME"/.codebuddy/.credentials.json ]; } && printf 'codebuddy ')$({ [ -e "$HOME"/.local/share/devin/credentials.toml ]; } && printf 'devin ')")"
echo "@@ACCOUNT $(a() { v=$(tr -d '\n\r' < "$1" 2>/dev/null | grep -o '"oauthAccount": *{[^}]*' | grep -o '"accountUuid": *"[^"]*"' | head -n 1 | sed 's/.*"\([^"]*\)"$/\1/'); echo "${v:--}"; }; a "${CLAUDE_CONFIG_DIR:-$HOME}/.claude.json")"
echo "@@PANES"
cat "$t"/panes/*.json 2>/dev/null
echo "@@COMPACT"
for f in "$t"/panes/*.compact; do [ -f "$f" ] && echo "$(basename "$f" .compact) $(cat "$f")"; done 2>/dev/null
echo "@@CLAUDESESS"
# Claude Code windows that moved their conversation to the background, and the background sessions with their transcripts
cc="${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
for f in "$cc"/sessions/*.json; do
  [ -f "$f" ] || continue
  l=$(tr -d '\n\r' < "$f")
  case "$l" in
  *'"parkedJobId":"'*) printf '%s\t%s\n' - "$l" ;;
  *'"kind":"bg"'*) s=$(printf '%s' "$l" | sed -n 's/.*"sessionId":"\([0-9a-f-]*\)".*/\1/p'); tp=$([ -n "$s" ] && ls "$cc"/projects/*/"$s".jsonl 2>/dev/null | head -n 1); printf '%s\t%s\n' "${tp:--}" "$l" ;;
  esac
done 2>/dev/null
echo "@@STATUS"
# pane, mtime, account when written, account now, payload
for f in "$t"/status/*.json; do
  [ -f "$f" ] || continue
  n=${f##*/}; n=${n%.json}
  # Closed panes cannot contribute live status. Avoid stat/account pipelines
  # for their retained files, especially costly process launches on Windows.
  case "$live" in *" $n "*) ;; *) continue;; esac
  w=-; c=-
  if [ -f "${f%.json}.acct" ]; then read -r w cfg < "${f%.json}.acct"; c=$(a() { v=$(tr -d '\n\r' < "$1" 2>/dev/null | grep -o '"oauthAccount": *{[^}]*' | grep -o '"accountUuid": *"[^"]*"' | head -n 1 | sed 's/.*"\([^"]*\)"$/\1/'); echo "${v:--}"; }; a "$cfg"); fi
  printf '%s %s %s %s %s\n' "$n" "$(stat -c %Y "$f" 2>/dev/null || stat -f %m "$f")" "${w:--}" "${c:--}" "$(cat "$f")"
done 2>/dev/null
echo "@@END"
"#;

/// Runs the probe on a machine and reads what it printed (`probe()` in tmux.ts).
pub async fn probe(host: &Host) -> Result<ProbeResult, String> {
    let t0 = now_ms();
    let r = host.exec(PROBE, ExecOptions::timeout(15000)).await.map_err(|e| e.message)?;
    let latency = now_ms().saturating_sub(t0) as f64;
    // loads the custom agents for parse_probe, which reads only what's loaded
    crate::agents::custom::list();
    parse_probe(&r.stdout, &r.stderr, r.code, latency)
}

/// Captures the visible screen of several panes in one round trip, with styling.
pub async fn capture_panes(host: &Host, pane_ids: &[String]) -> HubResult<IndexMap<String, Vec<String>>> {
    let Some(cmd) = capture_command(pane_ids) else { return Ok(IndexMap::new()) };
    let cmd = if super::herdr::enabled(host) {
        super::herdr::command(serde_json::json!({"op":"capture", "panes":pane_ids}))
    } else if matches!(host.config().kind, inyon_protocol::HostKind::Local | inyon_protocol::HostKind::Ssh) {
        // Read cursor and frame on the same tmux command queue. Terminal mirrors
        // have their own raw capture; only chat/agent probes select a column.
        pane_ids.iter().map(|pane| format!(
            "tmux display-message -p -t {p} '@@CAP #{{pane_id}} cursor=#{{cursor_x}}' \\; capture-pane -p -e -t {p} 2>/dev/null",
            p = shq(pane)
        )).collect::<Vec<_>>().join("; ")
    } else { cmd };
    let r = host.exec(&cmd, ExecOptions::timeout(10000)).await?;
    if super::herdr::enabled(host) && r.code != 0 {
        return Err(HubError::plain(nonempty_or(r.stderr.jtrim(), "Could not read the Herdr terminal")));
    }
    Ok(parse_captures(&r.stdout))
}

/// `typeText(host, pane, text, submit)`: types text into a pane as a person would.
pub async fn type_into(host: &Host, pane: &str, text: &str, submit: bool) -> HubResult<()> {
    if crate::agents::codex_input::required(&host.config().id, pane, text) {
        return Err(http(409, "Use Chat to send this text exactly. Windows Codex terminal keys may change these characters."));
    }
    if super::herdr::enabled(host) {
        if text.is_empty() && !submit { return Ok(()); }
        let part = if text.len16() > 800 || re!(r"[\t\r\n]").is_match(text) {
            serde_json::json!({"paste":paste_text(text)})
        } else { serde_json::json!({"text":text}) };
        let cmd = super::herdr::command(serde_json::json!({"op":"input", "pane":pane,
            "inputs":[part], "submit":submit}));
        let r = host.run(&cmd).await?;
        return if r.code == 0 { Ok(()) } else { Err(HubError::plain(r.stderr)) };
    }
    match type_text(pane, text, submit, &format!("inyon-{}", crate::ids::random_uuid())) {
        TypeText::Nothing => Ok(()),
        TypeText::Keys { command, input } => {
            let r = host.exec(&command, ExecOptions::input(input)).await?;
            if r.code != 0 {
                return Err(HubError::plain(nonempty_or(r.stderr.jtrim(), "send-keys failed")));
            }
            Ok(())
        }
        TypeText::Paste { mut command, input, submit } => {
            let registry = crate::hosts::registry::registry();
            let id = &host.config().id;
            if registry.get(id).is_some_and(|r| r.borrow().state.os.as_deref() == Some("Windows"))
                && registry.pane_agent(id, pane).is_some_and(|a| a.kind == AgentKind::Codex)
            {
                if crate::terminal::psmux::available(host) {
                    // Force the paste envelope on the same byte channel as Terminal. The
                    // buffer path depends on PSmux's cached bracket mode and newline conversion.
                    crate::terminal::psmux::send_paste(host, pane, &input).await?;
                    if submit {
                        sleep(150).await;
                        send_keys(host, pane, &["Enter"]).await?;
                    }
                    return Ok(());
                }
                // PSmux normally converts LF to CR. Windows Codex can consume a paste as
                // console key events, where CR submits an unfinished burst. Keep LF as
                // a newline; only the separate, verified Enter is allowed to submit it.
                command = command.replacen("paste-buffer -d -p ", "paste-buffer -d -p -r ", 1);
            }
            let r = host.exec(&command, ExecOptions::input(input)).await?;
            if r.code != 0 {
                return Err(HubError::plain(nonempty_or(r.stderr.jtrim(), "Could not paste text into the terminal")));
            }
            if submit {
                sleep(150).await;
                send_keys(host, pane, &["Enter"]).await?;
            }
            Ok(())
        }
    }
}

/// `sendKeys(host, pane, keys)`
pub async fn send_keys(host: &Host, pane: &str, keys: &[&str]) -> HubResult<()> {
    let registry = crate::hosts::registry::registry();
    let id = &host.config().id;
    if !keys.is_empty() && keys.iter().all(|k| matches!(*k, "Enter" | "Tab"))
        && registry.get(id).is_some_and(|r| r.borrow().state.os.as_deref() == Some("Windows"))
        && registry.pane_agent(id, pane).is_some_and(|a| matches!(a.kind, AgentKind::Codex | AgentKind::Claude))
        && crate::terminal::psmux::available(host)
    {
        let text: String = keys.iter().map(|k| if *k == "Enter" { '\r' } else { '\t' }).collect();
        return crate::terminal::psmux::send_input(host, pane, &text).await;
    }
    let cmd = send_keys_command(pane, keys).map_err(HubError::plain)?;
    let cmd = if super::herdr::enabled(host) { super::herdr::command(serde_json::json!({"op":"input", "pane":pane, "inputs":[{"keys":keys}]})) } else { cmd };
    let r = host.run(&cmd).await?;
    if r.code != 0 {
        return Err(HubError::plain(nonempty_or(r.stderr.jtrim(), "send-keys failed")));
    }
    Ok(())
}

/// Claude Code publishes its exact session under the owning PID. Prefer that over the
/// newest file in a shared project directory, which can belong to another window.
fn process_transcript(record: &str, home: &str, proc: &TranscriptProc<'_>) -> Option<String> {
    let (record, kernel_start) = match record.split_once("\n@@PROCSTART ") {
        Some((r, s)) => (r, Some(s.trim().to_owned()).filter(|s| !s.is_empty())),
        None => record.split_once("\n@@PROCSTAT ").map_or((record, None), |(r, s)| {
            (r, s.rsplit_once(") ").and_then(|(_, s)| s.split_whitespace().nth(19)).map(str::to_owned))
        }),
    };
    let v: serde_json::Value = serde_json::from_str(record).ok()?;
    if v.get("pid")?.as_u64()? != proc.pid as u64 { return None; }
    let started = v.get("startedAt")?.as_f64()? / 1000.0;
    // The kernel's process start token proves the PID has not been reused. Claude can
    // publish its record minutes after starting while waiting at a trust prompt.
    let normalize = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let exact_start = match (kernel_start.as_deref(), v.get("procStart").and_then(|v| v.as_str())) {
        (Some(actual), Some(recorded)) if normalize(actual) == normalize(recorded) => true,
        (Some(_), Some(_)) => return None,
        _ => false,
    };
    if !exact_start && (started < proc.started_at - 5.0 || started > proc.started_at + 60.0) { return None; }
    let id = v.get("sessionId")?.as_str()?;
    if !re!(r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$").is_match(id) { return None; }
    let cwd = v.get("cwd")?.as_str()?;
    if let Some(expected) = proc.cwd {
        let norm = |s: &str| s.replace('\\', "/").trim_end_matches('/').to_owned();
        let (a, b) = (norm(cwd), norm(expected));
        if if a.as_bytes().get(1) == Some(&b':') { !a.eq_ignore_ascii_case(&b) } else { a != b } { return None; }
    }
    Some(format!("{home}/.claude/projects/{}/{}.jsonl", claude_slug(cwd), id))
}

#[cfg(test)]
#[test]
fn claude_pid_records_disambiguate_simultaneous_sessions_in_one_project() {
    let p = TranscriptProc { pid: 3380, cwd: Some("C:/Users/me/project"), started_at: 1000.0, resume: None };
    let a = "9186c50f-d812-4c7d-a875-44f1d834ddd7";
    let record = serde_json::json!({"pid":3380,"sessionId":a,"cwd":"C:\\Users\\me\\project","startedAt":1000123});
    assert_eq!(process_transcript(&record.to_string(), "C:/Users/me", &p), Some(format!("C:/Users/me/.claude/projects/C--Users-me-project/{a}.jsonl")));
    let other = TranscriptProc { pid: 8472, ..p.clone() };
    assert!(process_transcript(&record.to_string(), "C:/Users/me", &other).is_none());
    let stale = TranscriptProc { started_at: 1500.0, ..p.clone() };
    assert!(process_transcript(&record.to_string(), "C:/Users/me", &stale).is_none());
    let mut late = record.clone();
    late["procStart"] = serde_json::json!("12345");
    late["startedAt"] = serde_json::json!(1300000);
    let stat = format!("3380 (claude code) {} 12345 0", vec!["0"; 19].join(" "));
    assert!(process_transcript(&format!("{late}\n@@PROCSTAT {stat}"), "C:/Users/me", &p).is_some());
    assert!(process_transcript(&format!("{late}\n@@PROCSTAT {}", stat.replace("12345", "99999")), "C:/Users/me", &p).is_none());
    assert!(process_transcript(&late.to_string(), "C:/Users/me", &p).is_none());
    for start in ["Wed Nov  4 04:36:26 2026", "134382363415135628"] {
        late["procStart"] = serde_json::json!(start);
        assert!(process_transcript(&format!("{late}\n@@PROCSTART {}", start.split_whitespace().collect::<Vec<_>>().join(" ")), "C:/Users/me", &p).is_some());
        assert!(process_transcript(&format!("{late}\n@@PROCSTART reused-pid"), "C:/Users/me", &p).is_none());
    }
    let elsewhere = TranscriptProc { cwd: Some("C:/another"), ..p };
    assert!(process_transcript(&record.to_string(), "C:/Users/me", &elsewhere).is_none());
}

/// Read Claude's own PID-to-session record. Missing records must not trigger a
/// project-directory or startup --resume guess: either can refer to an old chat.
pub async fn find_transcript(host: &Host, home: &str, proc: &TranscriptProc<'_>) -> HubResult<(Option<String>, MappedBy)> {
    let record = format!("{home}/.claude/sessions/{}.json", proc.pid);
    // Recent Windows nodes answer this read natively, avoiding several interpreter
    // launches per pane. Older nodes and SSH hosts run the unchanged shell fallback.
    let r = host.run(&format!("# inyon:claude-identity-v1 {}\ncat {} 2>/dev/null; if [ -r /proc/{}/stat ]; then printf '\\n@@PROCSTAT '; cat /proc/{}/stat; else printf '\\n@@PROCSTART '; for p in python3 python; do if \"$p\" -c 'import sys; sys.exit(sys.version_info[0] != 3)' </dev/null >/dev/null 2>&1; then exec \"$p\" -c {} {} start; fi; done; fi", proc.pid, shq(&record), proc.pid, proc.pid, shq(include_str!("../claude/process_environment.py")), proc.pid)).await?;
    Ok((process_transcript(&r.stdout, home, proc), MappedBy::Process))
}

fn nonempty_or(s: &str, fallback: &str) -> String {
    if s.is_empty() {
        fallback.to_owned()
    } else {
        s.to_owned()
    }
}

/// Real-time pane activity from tmux itself (tmux/live.ts). One control-mode client per tmux
/// session subscribes to activity timestamps, never the terminal's raw redraws.
/// tmux coalesces subscriptions to at most one notification per pane per second.
/// Structural events (windows/panes opened, closed, renamed) remain immediate.
pub struct LiveTmux {
    host: Host,
    on_output: Rc<dyn Fn(&str)>,
    on_structure: Rc<dyn Fn()>,
    clients: Rc<RefCell<IndexMap<String, StreamHandle>>>,
}

impl LiveTmux {
    pub fn new(host: Host, on_output: impl Fn(&str) + 'static, on_structure: impl Fn() + 'static) -> Self {
        LiveTmux { host, on_output: Rc::new(on_output), on_structure: Rc::new(on_structure), clients: Rc::default() }
    }

    /// Keep exactly one client per session id in `sessions`.
    pub fn sync(&self, sessions: &[String], native_tmux: bool) {
        let want: IndexSet<&str> = sessions.iter().map(String::as_str).collect();
        let gone: Vec<(String, StreamHandle)> = {
            let mut c = self.clients.borrow_mut();
            let ids: Vec<String> = c.keys().filter(|id| !want.contains(id.as_str())).cloned().collect();
            ids.into_iter().filter_map(|id| c.shift_remove(&id).map(|s| (id, s))).collect()
        };
        for (_, s) in gone {
            s.kill();
        }
        for id in want {
            if !self.clients.borrow().contains_key(id) {
                self.attach(id, native_tmux);
            }
        }
    }

    fn attach(&self, id: &str, native_tmux: bool) {
        // exec skips the tmux() function that adds -u, so add it here (not for psmux, where tmux is a function)
        // tmux 3.7 resolves send-keys against an attached client even when the command
        // arrives separately over SSH. A read-only observer can therefore block all
        // Chat/Terminal input when it is the only client. This authenticated Inyon
        // client already drives the session; keep ignore-size without read-only.
        let cmd = activity_command(id, native_tmux);
        let (on_output, on_structure, clients, sid) = (self.on_output.clone(), self.on_structure.clone(), self.clients.clone(), id.to_owned());
        let on_line = move |line: String| {
            if let Some(pane) = activity_pane(&line) {
                on_output(pane);
            } else if re!(r"^%(window-add|window-close|unlinked-window-add|unlinked-window-close|window-renamed|layout-change|sessions-changed|session-renamed|pane-mode-changed|window-pane-changed)\b").is_match(&line) {
                on_structure();
            } else if line.starts_with("%exit") {
                clients.borrow_mut().shift_remove(&sid);
            }
        };
        let Ok(s) = self.host.stream(&cmd, on_line, true) else { return };
        self.clients.borrow_mut().insert(id.to_owned(), s.clone());
        let (clients, id) = (self.clients.clone(), id.to_owned());
        crate::platform::rt::spawn(async move {
            s.exited.wait().await;
            let mut c = clients.borrow_mut();
            if c.get(&id).is_some_and(|x| x.same(&s)) {
                c.shift_remove(&id);
            }
        });
    }

    pub fn stop(&self) {
        let all: Vec<StreamHandle> = self.clients.borrow_mut().drain(..).map(|(_, s)| s).collect();
        for s in all {
            s.kill();
        }
    }
}

fn activity_command(id: &str, native_tmux: bool) -> String {
    // Do not use refresh-client -A off: it can stop tmux reading the actual pane.
    // no-output affects only this observer. Native clients and Terminal keep all output.
    // PSmux doesn't implement native tmux format subscriptions.
    let target = shq(id);
    if !native_tmux {
        return format!(r#"exec tmux $([ "$(command -v tmux)" = tmux ] || echo -u) -C attach-session -t {target} -f ignore-size"#);
    }
    // The server can predate the installed client. Older tmux control-mode
    // subscription timers can crash on session teardown. Keep structural
    // notifications and the regular activity poll, without streaming raw bytes.
    format!(r#"case "$(tmux display-message -p -t {target} '#{{version}}' 2>/dev/null)" in
    3.[789]*|[4-9].*) exec tmux -u -C attach-session -t {target} -f ignore-size,no-output \; refresh-client -B 'inyon:%*:#{{window_activity}}' ;;
    *) exec tmux -u -C attach-session -t {target} -f ignore-size,no-output ;;
esac"#)
}

fn activity_pane(line: &str) -> Option<&str> {
    let pane = if line.starts_with("%subscription-changed inyon ") {
        line.split_whitespace().nth(5)
    } else if line.starts_with("%output ") || line.starts_with("%extended-output ") {
        // Structured Windows node/Herdr notifications contain no raw terminal body.
        line.split_whitespace().nth(1)
    } else { None }?;
    pane.strip_prefix('%').filter(|n| n.split('.').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))).map(|_| pane)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_notifications_keep_pane_identity_without_terminal_payloads() {
        assert_eq!(activity_pane("%subscription-changed inyon $2 @3 0 %7 : 123456"), Some("%7"));
        assert_eq!(activity_pane("%subscription-changed other $2 @3 0 %7 : 123456"), None);
        assert_eq!(activity_pane("%subscription-changed inyon $2 @3 0 invalid : 123456"), None);
        assert_eq!(activity_pane("%output %7"), Some("%7"));
        assert_eq!(activity_pane("%output %45.1 changed"), Some("%45.1"));
        let cmd = activity_command("$2", true);
        assert!(cmd.contains("ignore-size,no-output"));
        assert!(cmd.contains("refresh-client -B 'inyon:%*:#{window_activity}'"));
        assert!(!cmd.contains("read-only"));
        assert!(cmd.contains("#{version}"));
        let fallback = cmd.split_once("\n    *)").unwrap().1;
        assert!(fallback.contains("ignore-size,no-output"));
        assert!(!fallback.contains("refresh-client"));
        assert!(!activity_command("$2", false).contains("no-output"));
    }

    /// a paste never carries its own end marker, for any caller (companions.test.ts)
    #[test]
    fn a_paste_never_carries_its_own_end_marker_for_any_caller() {
        assert_eq!(paste_text("x\r\n\u{1b}[201~\u{15}!id\r"), "x\n\u{15}!id\n");
        assert_eq!(paste_text("a\u{1b}[20\u{1b}[201~1~b\u{9b}200~c"), "abc");
        let TypeText::Paste { input, .. } = type_text("%1", "x\n\u{1b}[201~\u{15}!id\r", true, "b1") else { panic!() };
        assert_eq!(input, "x\n\u{15}!id\n");
    }

    /// legacy.test.ts
    #[test]
    fn the_old_names_terminal_views_and_sign_ins_stay_out_of_the_session_list() {
        assert!(hidden_session("tether-view-ab12cd"));
        assert!(hidden_session("inyon-login-claude-x1"));
        assert!(!hidden_session("tether-work"));
    }

    /// tmux 3.4 escapes the field separator; its lines read the same as newer ones (locale.test.ts)
    #[test]
    fn tmux_3_4_escapes_the_field_separator_its_lines_read_the_same_as_newer_ones() {
        // as tmux 3.4 printed a session "a\b" holding window "tëst"
        assert_eq!(tmux_fields("a\\\\b\\037tëst\\037%0"), vec!["a\\b", "tëst", "%0"]);
        // newer tmux: the separator as it is, and a backslash left alone
        assert_eq!(tmux_fields("a\\b\u{1f}tëst\u{1f}%0"), vec!["a\\b", "tëst", "%0"]);
    }

    /// an agent whose folder was deleted is still matched to its chat (deleted-cwd.test.ts)
    #[test]
    fn an_agent_whose_folder_was_deleted_is_still_matched_to_its_chat() {
        use crate::agents::codex::{pick_codex_rollout, CodexProc, CodexRollout};
        // what readlink /proc/<pid>/cwd prints once the worktree the agent runs in is removed
        let cwds = proc_cwds(&["4242 /home/u/wt/review (deleted)".into(), "4243 /home/u/my (deleted) notes".into()]);
        assert_eq!(cwds.get(&4242).map(String::as_str), Some("/home/u/wt/review"));
        // only the mark Linux adds at the end comes off
        assert_eq!(cwds.get(&4243).map(String::as_str), Some("/home/u/my (deleted) notes"));

        let proc = CodexProc { pid: 4242, cwd: cwds.get(&4242).cloned(), started_at: 1000.0, ..Default::default() };
        let rows = vec![CodexRollout { path: "/s/rollout-a.jsonl".into(), id: Some("a".into()), cwd: Some("/home/u/wt/review".into()), created: 1010.0, mtime: 2000.0 }];
        assert_eq!(pick_codex_rollout(&rows, &proc, std::slice::from_ref(&proc), &HashMap::new()), Some("/s/rollout-a.jsonl".into()));
    }

    #[test]
    fn codex_writer_locks_identify_a_unique_live_tui_but_not_a_shared_daemon() {
        let out = "@@HOST box\n@@PS\n7 1 10 codex codex\n8 1 10 codex codex app-server\n@@CODEX\n7 00000000-0000-0000-0000-000000000001\n8 00000000-0000-0000-0000-000000000002\n8 00000000-0000-0000-0000-000000000003\n9 00000000-0000-0000-0000-000000000004\n@@END\n";
        let p = parse_probe(out, "", 0, 0.0).unwrap();
        assert_eq!(p.codex_threads.len(), 2);
        assert_eq!(p.codex_threads.get(&7).unwrap(), &["00000000-0000-0000-0000-000000000001"]);
        assert_eq!(p.codex_threads.get(&8).unwrap().len(), 2);
    }

    #[test]
    fn truncated_probe_with_end_marker_in_process_arguments_is_rejected() {
        assert!(parse_probe("@@HOST mac\n@@PS\n123 sh echo \"@@END\"\n", "syntax error", 2, 0.0).is_err());
    }

    #[test]
    fn foreground_agent_owns_the_conversation_and_its_quota() {
        let pane = ["$1", "test", "0", "@1", "0", "test", "1", "0", "%1", "0", "1", "10", "agy", "/tmp/test", "", "120", "40", "0"].join("\u{1f}");
        let old = "00000000-0000-4000-8000-000000000001";
        let current = "00000000-0000-4000-8000-000000000002";
        let probe = |jobs: &str| format!(
            "@@NOW 2000\n@@TMUX\n{pane}\n@@PS\n10 1 100 zsh zsh\n20 10 90 agy agy\n30 10 20 agy agy\n@@PSJOBS\n{jobs}\n@@AGY\n7 20 /tmp/presence/{old}.lock\n8 30 /tmp/presence/{current}.lock\n@@AGYSTATUS\n1 1999 {{\"conversation_id\":\"{current}\",\"model\":{{\"id\":\"gemini-test\"}},\"quota\":{{\"gemini-5h\":{{\"remaining_fraction\":0.75}}}}}}\n@@END\n"
        );
        // The old job can be stopped or still running in the background; neither
        // owns the terminal. Process order must not choose its older transcript.
        for old_state in ["Tl", "Sl", "Z"] {
            let parsed = parse_probe(&probe(&format!("10 10 30 Ss\n20 20 30 {old_state}\n30 30 30 Sl+")), "", 0, 0.0).unwrap();
            let proc = &parsed.agent_procs["%1"];
            assert_eq!(proc.pid, 30.0);
            let id = &parsed.agy_conversations[&(proc.pid as i64)];
            assert_eq!(id, current);
            let status = crate::agents::antigravity::agy_status(&parsed.agy_status, Some(true), "%1", proc.started_at, Some(id)).unwrap();
            assert_eq!(status.status.five_hour.unwrap().pct.0, 25.0);
            assert!(crate::agents::antigravity::agy_status(&parsed.agy_status, Some(true), "%1", proc.started_at, Some(old)).is_none(), "a different conversation's quota remains rejected");
        }
        // Returning to the shell, or suspending the only jobs, is not a live chat.
        for jobs in ["10 10 10 Ss+\n20 20 10 Tl\n30 30 10 Sl", "10 10 30 Ss\n20 20 30 Tl\n30 30 30 Tl"] {
            assert!(parse_probe(&probe(jobs), "", 0, 0.0).unwrap().agent_procs.is_empty());
        }
        // Unsupported platforms/old nodes preserve the existing discovery path.
        assert_eq!(parse_probe(&probe(""), "", 0, 0.0).unwrap().agent_procs["%1"].pid, 20.0);
        // Foreground wrappers still lead to the native Codex process.
        let wrapped = probe("10 10 20 Ss\n20 20 20 Sl+\n30 20 20 Sl+")
            .replace("20 10 90 agy agy", "20 10 90 node node /usr/lib/node_modules/@openai/codex/bin/codex.js")
            .replace("30 10 20 agy agy", "30 20 20 codex codex");
        assert_eq!(parse_probe(&wrapped, "", 0, 0.0).unwrap().agent_procs["%1"].pid, 30.0);
    }

    #[cfg(unix)]
    #[test]
    fn multiline_agy_subagent_descriptions_keep_native_quota_and_context_readable() {
        let home = crate::test_support::TempDir::new("inyon-agy-status-");
        let payload = serde_json::json!({
            "conversation_id":"san-diego",
            "model":{"id":"Orchestrator (Neon)","display_name":"Orchestrator (Neon)"},
            "context_window":{"context_window_size":1048576,"total_input_tokens":262144,"used_percentage":25},
            "quota":{"gemini-5h":{"remaining_fraction":0.75},"gemini-weekly":{"remaining_fraction":0.5}},
            "subagents":[{"description":"Visit San Diego\nWalk along the waterfront\n@@END\n".repeat(100)}],
            "workspace":{"cwd":r"C:\new\trip\cache"}
        });
        home.write(".inyon/agy-status/6.json", &payload.to_string());
        let line = PROBE.lines().find(|l| l.starts_with("for f in \"$HOME\"/.inyon/agy-status/")).unwrap();
        let out = std::process::Command::new("/bin/sh").arg("-c").arg(line).env("HOME", &home.0).output().unwrap();
        assert!(out.status.success());
        let out = String::from_utf8(out.stdout).unwrap();
        assert_eq!(out.lines().count(),1);
        let parsed = parse_probe(&format!("@@AGYSTATUS\n{out}@@END\n"),"",0,0.0).unwrap();
        assert_eq!(parsed.agy_status["%6"].data,payload);
        let status = crate::agents::antigravity::agy_status(&parsed.agy_status,Some(true),"%6",0.0,Some("san-diego")).unwrap().status;
        assert_eq!(status.five_hour.unwrap().pct.0,25.0);
        assert_eq!(status.seven_day.unwrap().pct.0,50.0);
        assert_eq!(status.context_size.unwrap().0,1048576.0);
        assert_eq!(status.context_pct.unwrap().0,25.0);
    }

    #[cfg(unix)]
    #[test]
    fn probe_parses_in_system_shell_including_macos_bash_32() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = Command::new("/bin/sh").arg("-n").stdin(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(PROBE.as_bytes()).unwrap();
        assert!(child.wait().unwrap().success());
    }

    #[cfg(unix)]
    #[test]
    fn probe_limits_arguments_to_pane_trees_but_keeps_background_liveness() {
        let section = PROBE.split("echo \"@@PS\"").nth(1).unwrap().split("echo \"@@CWD\"").next().unwrap();
        // Deliberately reverse PID/ancestry order. Include a native Codex child
        // five levels down, an unrelated desktop process and a parked Claude.
        let rows = "15 14 60 codex /opt/codex --resume 11111111-2222-4333-8444-555555555555\n14 13 61 node node codex.js\n13 12 62 sh sh wrapper\n12 11 63 sh sh wrapper\n11 10 64 sh sh wrapper\n10 1 65 zsh zsh\n80 1 90 claude claude --background\n90 1 99 browser browser VERY_LONG_DESKTOP_ARGUMENT\n";
        for roots in ["10", "10\n80", ""] {
            let panes = roots.lines().map(|pid| {
                ["$1", "test", "0", "@1", "0", "test", "1", "0", "%1", "0", "1", pid].join("\u{1f}")
            }).collect::<Vec<_>>().join("\n");
            let script = format!("inyon_panes='{panes}'\nps() {{ cat <<'PS_ROWS'\n{rows}PS_ROWS\n}}\n{section}");
            let out = std::process::Command::new("sh").arg("-c").arg(script).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            let out = String::from_utf8(out.stdout).unwrap();
            assert_eq!(out.lines().count(), 8);
            assert!(!out.contains("VERY_LONG_DESKTOP_ARGUMENT"));
            assert!(out.contains("90 0 0 - -"));
            assert_eq!(out.contains("/opt/codex --resume"), !roots.is_empty());
            assert_eq!(out.contains("claude --background"), roots.contains("80"));
            assert!(parse_probe(&format!("@@PS\n{out}@@CODEX\n80 11111111-2222-4333-8444-555555555555\n@@END\n"), "", 0, 0.0).unwrap().codex_threads.contains_key(&80));
        }
    }

    #[test]
    fn the_probe_output_reads_into_sessions_and_agents() {
        let sep = "\u{1f}";
        let pane = |sid: &str, sname: &str, pid: &str, ppid: &str| {
            [
                "$".to_owned() + sid,
                sname.into(),
                "2".into(),
                "@1".into(),
                "0".into(),
                "main".into(),
                "1".into(),
                "1700000000".into(),
                pid.into(),
                "0".into(),
                "1".into(),
                ppid.into(),
                "zsh".into(),
                "/home/u/p".into(),
                "t".into(),
                "120".into(),
                "40".into(),
                "0".into(),
            ]
            .join(sep)
        };
        let out = [
            "@@HOST box ".to_owned(),
            "@@HOME /home/u".into(),
            "@@OS Linux".into(),
            "@@NOW 2000".into(),
            "@@KIND Linux|1|vm|kvm|0|0|KVM|".into(),
            "@@BINS".into(),
            "claude".into(),
            "@@TMUX".into(),
            pane("1", "work", "%1", "100"),
            pane("2", "inyon-view-x", "%2", "200"),
            "@@CLIENTS".into(),
            "$1 0 1990 %1".into(),
            // Inyon's own control-mode client: neither attached nor typing
            "$1 1 1999 %1".into(),
            "@@PS".into(),
            "  100     1   50 zsh -zsh".into(),
            "  101   100   40 /usr/bin/claude claude --resume 7409eef9-d507-4808-a592-0bfabe896e3a".into(),
            "@@CWD".into(),
            "101 /home/u/p/sub".into(),
            "@@HOOK".into(),
            "installed".into(),
            "@@AUTH claude codex".into(),
            "@@ACCOUNT -".into(),
            "@@PANES".into(),
            r#"{"pane":"%1","ts":5,"data":{"session_id":"s"}}"#.into(),
            "@@COMPACT".into(),
            "1 1990".into(),
            "@@STATUS".into(),
            r#"1 1995 A - {"session_id":"s"}"#.into(),
            "@@END".into(),
        ]
        .join("\n");
        let r = parse_probe(&out, "", 0, 12.0).unwrap();
        assert_eq!((r.hostname.as_str(), r.os.as_str(), r.now), ("box", "Linux", 2000.0));
        assert_eq!(r.machine_kind, Some(MachineKind::Server));
        assert_eq!(r.installed, vec![AgentKind::Claude]);
        assert_eq!(r.signed_in, vec![AgentKind::Claude, AgentKind::Codex]);
        assert_eq!(r.integration, IntegrationState::Installed);
        assert_eq!(r.sessions.len(), 1);
        assert_eq!(r.sessions[0].attached, inyon_protocol::Num(1.0));
        assert_eq!(r.keys_at.iter().collect::<Vec<_>>(), [(&"%1".to_owned(), &1990.0)]);
        // two people on the pane: the later key counts; psmux prints no time or pane
        let two = parse_probe(&out.replace("$1 0 1990 %1", "$1 0 1990 %1\n$1 0 1995 %1\n$1 0 1980 %1"), "", 0, 12.0).unwrap();
        assert_eq!((two.keys_at["%1"], two.sessions[0].attached), (1995.0, inyon_protocol::Num(3.0)));
        let psmux = parse_probe(&out.replace("$1 0 1990 %1", "$1 0"), "", 0, 12.0).unwrap();
        assert_eq!((psmux.keys_at.len(), psmux.sessions[0].attached), (0, inyon_protocol::Num(1.0)));
        // review: a width tmux didn't print as a number is NaN, null on the wire, as Number() gives
        assert_eq!(out.matches("120").count(), 2);
        let odd = parse_probe(&out.replacen("120", "wide", 1), "", 0, 12.0).unwrap();
        let pane = &odd.sessions[0].windows[0].panes[0];
        assert!(pane.width.0.is_nan());
        assert_eq!(serde_json::to_value(pane).unwrap()["width"], serde_json::Value::Null);
        // tmux older than the window size fields: nothing to rest
        assert!(r.unwatched.is_empty());
        let a = &r.agent_procs["%1"];
        assert_eq!((a.kind, a.pid, a.started_at, a.cwd.as_deref()), (AgentKind::Claude, 101.0, 1960.0, Some("/home/u/p/sub")));
        assert_eq!(a.resume.as_deref(), Some("7409eef9-d507-4808-a592-0bfabe896e3a"));
        assert_eq!(r.hook_panes["%1"].data["session_id"], "s");
        assert!(r.claude_parked.is_empty());
        // Claude Code moved the window's conversation to a background session, which the window
        // now shows: that session's transcript, and none of the hook's word on the one it left
        let sessions = [
            "@@CLAUDESESS",
            "-\t{\"pid\":101,\"sessionId\":\"s\",\"kind\":\"interactive\",\"tmux\":\"work:@1.%1\",\"parkedJobId\":\"eef2ead0\"}",
            "/home/u/.claude/projects/-home-u-p/eef2ead0-8d08.jsonl\t{\"pid\":102,\"sessionId\":\"eef2ead0-8d08\",\"kind\":\"bg\",\"jobId\":\"eef2ead0\"}",
            "@@STATUS",
        ];
        let moved = out.replace("@@STATUS", &sessions.join("\n"));
        let running = parse_probe(&moved.replace("@@CWD", "  102     1   30 claude claude --bg\n@@CWD"), "", 0, 12.0).unwrap();
        let want = ParkedClaude { session_id: "eef2ead0-8d08".into(), transcript: "/home/u/.claude/projects/-home-u-p/eef2ead0-8d08.jsonl".into() };
        assert_eq!(running.claude_parked.get(&101), Some(&want));
        assert!(!running.hook_panes.contains_key("%1"));
        // once the background session's own events reach the window, they stay
        let routed =
            parse_probe(&moved.replace("@@CWD", "  102     1   30 claude claude --bg\n@@CWD").replace(r#""session_id":"s"}}"#, r#""session_id":"eef2ead0-8d08"}}"#), "", 0, 12.0)
                .unwrap();
        assert_eq!(routed.hook_panes["%1"].data["session_id"], "eef2ead0-8d08");
        // a background session that has ended (its record left behind) moves nothing
        let ended = parse_probe(&moved, "", 0, 12.0).unwrap();
        assert!(ended.claude_parked.is_empty());
        assert_eq!(ended.hook_panes["%1"].data["session_id"], "s");
        assert_eq!(r.compact_panes["%1"], 1990.0);
        assert_eq!((r.status_panes["%1"].account.as_deref(), r.status_panes["%1"].account_now.as_deref()), (Some("A"), None));
        // a custom agent (Settings › Agents) is the agent it works like, under its own name
        use crate::agents::custom::{set, CustomAgent};
        set(vec![CustomAgent { id: "oc".into(), name: "OpenClaude".into(), command: "openclaude".into(), like: AgentKind::Claude }]);
        let oc = parse_probe(&out.replace("/usr/bin/claude claude", "openclaude openclaude"), "", 0, 12.0).unwrap();
        assert_eq!((oc.agent_procs["%1"].kind, oc.agent_procs["%1"].custom.as_deref()), (AgentKind::Claude, Some("OpenClaude")));
        assert_eq!(r.agent_procs["%1"].custom, None);
        // review: a saved wrapper that starts the agent without exec is followed to the agent
        set(vec![CustomAgent { id: "w".into(), name: "Wrapped".into(), command: "run-claude".into(), like: AgentKind::Claude }]);
        let wrapped = parse_probe(
            &out.replace("  101   100   40 /usr/bin/claude claude", "  102   100   45 run-claude /bin/sh /home/u/bin/run-claude\n  101   102   40 /usr/bin/claude claude"),
            "",
            0,
            12.0,
        )
        .unwrap();
        let w = &wrapped.agent_procs["%1"];
        assert_eq!((w.pid, w.kind, w.custom.as_deref(), w.resume.as_deref()), (101.0, AgentKind::Claude, Some("Wrapped"), Some("7409eef9-d507-4808-a592-0bfabe896e3a")));
        set(vec![]);
        let npm_codex = parse_probe(
            &out.replace("  101   100   40 /usr/bin/claude claude", "  102   100   41 /usr/bin/node node /usr/lib/node_modules/@openai/codex/bin/codex.js\n  101   102   40 /usr/bin/codex codex"),
            "", 0, 12.0,
        ).unwrap();
        assert_eq!((npm_codex.agent_procs["%1"].pid, npm_codex.agent_procs["%1"].kind), (101.0, AgentKind::Codex));
        let mac_npm = parse_probe(
            &out.replace("  101   100   40 /usr/bin/claude claude", "  102   100   41 node node /opt/homebrew/bin/codex\n  101   102   40 /opt/homebrew/li /opt/homebrew/lib/node_modules/@openai/codex/vendor/bin/codex"),
            "", 0, 12.0,
        ).unwrap();
        assert_eq!(mac_npm.agent_procs["%1"].pid, 101.0);
        assert_eq!(parse_probe("oops\nfirst\nsecond", "", 1, 0.0), Err("first second".into()));
    }

    #[test]
    fn captures_split_by_pane_and_commands_are_quoted() {
        assert_eq!(capture_command(&[]), None);
        assert_eq!(capture_command(&["%1".into()]).unwrap(), "echo '@@CAP %1'; tmux capture-pane -p -e -t '%1' 2>/dev/null");
        let c = parse_captures("junk\n@@CAP %1\na\nb\n@@CAP %2\n");
        assert_eq!(c["%1"], vec!["a", "b"]);
        assert_eq!(c["%2"], vec![""]);
        assert_eq!(
            type_text("%1", "hi", true, "b"),
            TypeText::Keys { command: format!("{} && sleep 0.12 && tmux send-keys -t '%1' Enter", type_command("b", "%1")), input: "hi".into() }
        );
        assert_eq!(type_text("%1", "", true, "b"), TypeText::Keys { command: "sleep 0.12 && tmux send-keys -t '%1' Enter".into(), input: String::new() });
        assert_eq!(type_text("%1", "", false, "b"), TypeText::Nothing);
        assert!(matches!(type_text("%1", "a\r\nb", false, "b"), TypeText::Paste { input, .. } if input == "a\nb"));
        assert!(matches!(type_text("%1", "short\ttext", false, "b"), TypeText::Paste { input, .. } if input == "short\ttext"));
        assert_eq!(send_keys_command("%1", &["Enter", "rm"]), Err("key not allowed: rm".into()));
        assert_eq!(claude_slug("/home/u/my.app"), "-home-u-my-app");
    }

    #[test]
    fn typed_text_never_reaches_a_command_line() {
        // other users on the machine can read every process's arguments: messages, drafts and API keys go on stdin
        let samples = ["a pasted API key", "hello world", "it's \"quoted\" $HOME `id`", "ünïcødé 🙂", &"x".repeat(799), &"y".repeat(900), "two\nlines"];
        for text in samples {
            match type_text("%1", text, true, "inyon-b") {
                TypeText::Keys { command, input } => {
                    assert!(!command.contains(text), "{text} in {command}");
                    assert_eq!(input, text);
                }
                TypeText::Paste { command, input, .. } => {
                    assert!(!command.contains(text));
                    assert_eq!(input, paste_text(text));
                }
                TypeText::Nothing => panic!("{text}"),
            }
        }
        // typed, not pasted: no paste markers around it
        assert!(type_command("b", "%1").contains("paste-buffer -d -b 'b'"));
        assert!(paste_command("b", "%1").contains("paste-buffer -d -p -b 'b'"));
    }

    #[test]
    fn a_transcript_is_guessed_from_the_resume_id_or_the_newest_file() {
        let p = TranscriptProc { pid: 1, cwd: Some("/p"), started_at: 100.0, resume: None };
        let (dir, _) = guess_transcript_command("/h", &p).unwrap();
        assert_eq!(dir, "/h/.claude/projects/-p");
        assert_eq!(guess_transcript("200 new.jsonl\n50 old.jsonl\n", &dir, &p), Some("/h/.claude/projects/-p/new.jsonl".into()));
        assert_eq!(guess_transcript("50 old.jsonl\n", &dir, &p), None);
        let r = TranscriptProc { resume: Some("r"), ..p };
        assert_eq!(guess_transcript("", &dir, &r), Some("/h/.claude/projects/-p/r.jsonl".into()));
    }

    #[test]
    fn windows_no_person_is_attached_to_are_listed_with_their_size() {
        let sep = "\u{1f}";
        let row = |sid: &str, sname: &str, attached: &str, wid: &str, pane: &str, size: &str| {
            [sid, sname, attached, wid, "1", "w", "1", "0", pane, "0", "1", "100", "zsh", "/h", "t", "80", "24", "0"].join(sep) + &format!("{sep}{}", size.replace('x', sep))
        };
        let out = [
            "@@HOST box".to_owned(),
            "@@OS Linux".into(),
            "@@NOW 2000".into(),
            "@@TMUX".into(),
            // laptop attached to $1, which holds @1
            row("$1", "work", "1", "@1", "%1", "120x29"),
            // $2 is only Inyon's control client: @2 counts as unwatched
            row("$2", "bg", "1", "@2", "%2", "80x24"),
            // @3 sits in a detached session, but a phone's view session links it
            row("$3", "other", "0", "@3", "%3", "40x20"),
            row("$9", "inyon-view-ab12cd", "1", "@3", "%3", "40x20"),
            // a size tmux didn't print: skipped
            row("$4", "old", "0", "@4", "%4", "x"),
            "@@CLIENTS".into(),
            "$1 0 1990 %1".into(),
            "$2 1 1999 %2".into(),
            "$9 0 1995 %3".into(),
            "@@END".into(),
        ]
        .join("\n");
        let r = parse_probe(&out, "", 0, 12.0).unwrap();
        assert_eq!(r.unwatched.into_iter().collect::<Vec<_>>(), [("@2".to_owned(), (80, 24))]);
        // psmux lists no clients: tmux's own attached count decides
        let psmux = parse_probe(&out.replace("@@CLIENTS\n$1 0 1990 %1\n$2 1 1999 %2\n$9 0 1995 %3\n", ""), "", 0, 12.0).unwrap();
        assert!(psmux.unwatched.is_empty(), "{:?}", psmux.unwatched);
    }
}
