//! Message rewind drives only the CLI's chat-only picker. The displayed
//! label is a cross-check, never the identity of a message (it can repeat).
use super::*;
use super::super::{branch, driving::is_driving, screen::unstyle};

// A restored Claude paste may contain a native folded middle and matching
// paste delimiters. Only use this evidence after a verified picker action.
fn restored_claude_paste(draft: &str, expected: &str) -> bool {
    let Some((open, rest)) = draft.trim().split_once('\n') else { return false; };
    let Some((body, close)) = rest.rsplit_once('\n') else { return false; };
    if !re!(r#"^<pasted_content id="[A-Za-z0-9_-]+">$"#).is_match(open)
        || close.trim() != open.replacen('<', "</", 1) { return false; }
    let marker = re!(r"\[\.\.\.Truncated text #\d+ \+([1-9]\d*) lines?\.\.\.\]");
    let Some(m) = marker.captures(body) else { return squash(body) == squash(expected); };
    let span = m.get(0).unwrap();
    let head = squash(&body[..span.start()]);
    let tail = squash(&body[span.end()..]);
    let full = squash(expected);
    head.chars().count() >= 32 && tail.chars().count() >= 32
        && head.len() + tail.len() < full.len()
        && full.starts_with(&head) && full.ends_with(&tail)
        && m[1].parse::<usize>().ok().is_some_and(|n|
            {
                // Count lines in the original. A narrow terminal can wrap the
                // visible marker or its neighbours onto extra screen rows.
                let mut bytes = 0;
                let mut hidden = 0;
                for ch in expected.chars() {
                    if ch == '\n' && bytes >= head.len() && bytes <= full.len() - tail.len() { hidden += 1; }
                    if !crate::js::text::is_space(ch) { bytes += ch.len_utf8(); }
                }
                n == hidden
            })
}

fn label_matches(label: &str, prompt: &str) -> bool {
    // AGY truncates long picker entries with three ASCII dots. Only trim
    // a trailing marker, never ellipses embedded in a prompt.
    let label = label.trim_end();
    let label = squash(label.strip_suffix("...").unwrap_or(label).trim_end_matches('…'));
    let prompt = squash(prompt);
    !label.is_empty() && !prompt.is_empty() && (prompt.starts_with(&label) || label.starts_with(&prompt))
}

// Codex may scroll the entire prompt header off screen. Only accept
// the continuous inverse-video tail at the top of its transcript picker,
// never similarly worded plain output or a different visible selection.
fn selected_prompt(kind: AgentKind, lines: &[String], expected: &str) -> bool {
    if let Some(label) = picked(kind, lines) { return label_matches(&label, expected); }
    if kind != AgentKind::Codex || codex_browsing(lines).is_none() { return false; }
    let suffix: Vec<_> = lines.iter()
        .take_while(|l| super::super::screen::inverse_prompt_text(l))
        .map(|l| unstyle(l).text)
        .take_while(|l| l.starts_with("  "))
        .collect();
    if suffix.len() < 2 { return false; }
    let shown = squash(&suffix.concat());
    shown.chars().count() >= 64 && squash(expected).ends_with(&shown)
}

fn picked(kind: AgentKind, lines: &[String]) -> Option<String> {
    if kind == AgentKind::Codex { return codex_browsing(lines)?.selected; }
    let text: Vec<_> = lines.iter().map(|l| unstyle(l).text).collect();
    let (title, detail, marker, footer) = match kind {
        AgentKind::Claude => ("Rewind", "Restore the code and/or conversation", "❯ ", "Enter to continue"),
        AgentKind::Antigravity => ("Rewind Conversation (chat only)", "Workspace and artifact files are left untouched.", "> ", "enter Select"),
        _ => return None,
    };
    let start = text.iter().rposition(|l| l.trim() == title)?;
    let menu = &text[start + 1..];
    let end = menu.iter().rposition(|l| l.to_ascii_lowercase().contains(&footer.to_ascii_lowercase()))?;
    if !squash(&menu[..end].join("")).contains(&squash(detail)) { return None; }
    let mut choices = menu[..end].iter().filter_map(|l| l.trim().strip_prefix(marker));
    let label = choices.next()?;
    choices.next().is_none().then(|| label.trim().to_owned())
}

// A file restore can precede "Restore conversation". Do not assume option 1.
fn claude_choice(lines: &[String], prompt: &str) -> Option<i32> {
    let text: Vec<_> = lines.iter().map(|l| unstyle(l).text).collect();
    let start = text.iter().rposition(|l| l.contains("Confirm you want to restore")
        || matches!(l.trim(), "Restore to the point before you sent this message:"
            | "Restore the conversation to the point before you sent this message:"))?;
    let menu = &text[start..];
    let quote = menu.iter().find_map(|l| l.trim().strip_prefix('│').map(str::trim).filter(|s| !s.is_empty()))?;
    if !label_matches(quote, prompt) { return None; }
    let mut options = Vec::new();
    for line in menu {
        let line = line.trim();
        let name = line.trim_start_matches('❯').trim();
        if let Some((n, label)) = name.split_once(". ") {
            if n.parse::<usize>().is_ok() { options.push((line.starts_with('❯'), label)); }
        } else if line.starts_with('❯') && name == "Restore conversation" {
            return Some(0);
        }
    }
    let target = options.iter().position(|(_, label)| *label == "Restore conversation")?;
    let current = options.iter().position(|(active, _)| *active)?;
    Some(target as i32 - current as i32)
}

struct Picker<'a> {
    host: Host,
    id: &'a str,
    pane: &'a str,
    pid: u32,
    point: &'a ForkPoint,
    until: u64,
}

impl Picker<'_> {
    fn verify(&self) -> HubResult<()> {
        let a = registry().pane_agent(self.id, self.pane);
        if !a.is_some_and(|a| a.pid == self.pid && a.kind == self.point.agent && a.codex_side != Some(true)
            && a.session_id.as_deref() == Some(self.point.session_id.as_str())) {
            return Err(http(409, "The active conversation changed. Refresh before rewinding."));
        }
        Ok(())
    }

    // During Codex rollback the status line can disappear for a frame.
    // Once Enter has been sent, only observe. Never replay the picker or
    // trust the restored text alone, even if two prompts are identical.
    async fn verify_restored(&self) -> HubResult<()> {
        if self.point.agent != AgentKind::Codex { return self.verify(); }
        for delay in [80, 160, 300, 500, 800, 1000] {
            let a = registry().pane_agent(self.id, self.pane);
            if !a.is_some_and(|a| a.pid == self.pid && a.kind == AgentKind::Codex
                && a.codex_side != Some(true) && a.session_id.is_none()) {
                break;
            }
            registry().refresh(self.id, 0);
            sleep(delay).await;
        }
        self.verify()
    }

    async fn keys(&self, keys: &[&str]) -> HubResult<()> {
        self.verify()?;
        send_keys(&self.host, self.pane, keys).await
    }

    async fn capture(&self) -> HubResult<Vec<String>> {
        let mut caps = capture_panes(&self.host, &[self.pane.to_owned()]).await?;
        caps.shift_remove(self.pane).ok_or_else(|| http(409, "The terminal is unavailable."))
    }

    // Send one picker movement and read the first frame in a single SSH
    // round trip. Validate every highlight on the Hub before the next key.
    async fn move_and_capture(&self, key: &str) -> HubResult<Vec<String>> {
        self.move_many(key, 1).await
    }

    async fn move_many(&self, key: &str, count: usize) -> HubResult<Vec<String>> {
        self.verify()?;
        if crate::tmux::herdr::enabled(&self.host) || (on_psmux(self.id) && key == "Enter")
            || (self.host.config().kind != inyon_protocol::HostKind::Ssh && !on_psmux(self.id)) {
            self.keys(&vec![key; count]).await?;
            return Ok(Vec::new());
        }
        let p = shq(self.pane);
        let command = if key == "open" {
            format!("tmux send-keys -t {p} Escape && sleep 0.12 && tmux send-keys -t {p} Escape")
        } else {
            format!("tmux send-keys -t {p} {}", vec![shq(key); count].join(" "))
        };
        let cmd = if on_psmux(self.id) {
            format!("{command} && sleep 0.12 && echo {} && tmux capture-pane -p -e -t {p}", shq(&format!("@@CAP {}",self.pane)))
        } else {
            format!("{command} && sleep 0.055 && tmux display-message -p -t {p} '@@CAP #{{pane_id}} cursor=#{{cursor_x}}' \\; capture-pane -p -e -t {p}")
        };
        let r = self.host.run(&cmd).await?;
        if r.code != 0 { return Err(http(409, "The terminal did not confirm the rewind selection.")); }
        Ok(crate::tmux::tmux::parse_captures(&r.stdout).shift_remove(self.pane).unwrap_or_default())
    }

    async fn selection(&self, previous: &[String], expected: &str, first: Vec<String>) -> HubResult<Vec<String>> {
        if first != previous && selected_prompt(self.point.agent, &first, expected) {
            return Ok(first);
        }
        for poll in 0..18 {
            if poll > 0 || !first.is_empty() { sleep(if poll < 4 { 55 } else { 90 }).await; }
            let lines = self.capture().await?;
            if lines != previous && selected_prompt(self.point.agent, &lines, expected) {
                return Ok(lines);
            }
        }
        Err(http(409, "Could not verify the selected prompt in the terminal. Rewind cancelled."))
    }

    async fn claude_confirm(&self, prompt: &str) -> HubResult<()> {
        let mut frame = self.move_and_capture("Enter").await?;
        let mut moved = false;
        for poll in 0..25 {
            if poll > 0 || frame.is_empty() {
                if poll > 0 { sleep(if poll <= 3 { 60 } else { 100 }).await; }
                frame = self.capture().await?;
            }
            match claude_choice(&frame, prompt) {
                Some(0) => return Ok(()),
                Some(n) if !moved && n.abs() <= 4 => {
                    self.keys(&vec![if n > 0 { "Down" } else { "Up" }; n.unsigned_abs() as usize]).await?;
                    moved = true;
                }
                _ => {}
            }
        }
        Err(http(409, "Claude did not offer a verified conversation-only restore."))
    }

    async fn navigate(&self, steps: &[String]) -> HubResult<()> {
        let codex = self.point.agent == AgentKind::Codex;
        self.verify()?;
        let open = || async {
            if !crate::tmux::herdr::enabled(&self.host)
                && (self.host.config().kind == inyon_protocol::HostKind::Ssh || on_psmux(self.id)) {
                self.move_and_capture("open").await
            } else {
                self.keys(&["Escape"]).await?;
                sleep(125).await;
                self.keys(&["Escape"]).await?;
                Ok(Vec::new())
            }
        };
        let mut first = open().await?;
        let mut frame = if codex { Vec::new() } else {
            match self.selection(&[], "(current)", std::mem::take(&mut first)).await {
                Ok(frame) => frame,
                Err(e) if self.point.agent == AgentKind::Antigravity => {
                    // A freshly resumed CLI can consume Escape dismissing a
                    // startup tip. Retry only opening an idle empty composer,
                    // never navigation, confirmation, or an uncertain restore.
                    let s = current_screen(self.id, self.pane).await?;
                    if s.input_visible != Some(true) || s.working || nonempty(&s.draft)
                        || s.prompt.is_some() || s.dialog.is_some() || self.steps()?.as_slice() != steps {
                        return Err(e);
                    }
                    self.verify()?;
                    self.selection(&[], "(current)", open().await?).await?
                }
                Err(e) => return Err(e),
            }
        };
        // Count from the live tail. Repeated or wrapped labels cannot cause an
        // early stop. Wait for the highlight to move before advancing again.
        let mut index = 0;
        while index < steps.len() {
            if now_ms() >= self.until { return Err(http(409, "Rewind timed out before confirmation.")); }
            // Only batch navigation within Claude's read-only picker. No
            // confirm keys in the batch. Reject a short move even when the
            // truncated highlight could describe another row in this span.
            let count = if self.point.agent == AgentKind::Claude && steps.len() - index >= 8 && !crate::tmux::herdr::enabled(&self.host) {
                (steps.len() - index).min(24)
            } else { 1 };
            let end = index + count - 1;
            let next = if codex && index == 0 { std::mem::take(&mut first) }
                else { self.move_many(if codex { "Left" } else { "Up" }, count).await? };
            frame = self.selection(&frame, &steps[end], next).await?;
            if count > 1 {
                let label = picked(AgentKind::Claude, &frame).unwrap_or_default();
                if steps[index.saturating_sub(1)..end].iter().any(|s| label_matches(&label, s)) {
                    return Err(http(409, "Cannot distinguish these rewind points. Use the terminal."));
                }
            }
            index += count;
        }
        let target = steps.last().unwrap();
        if self.point.agent == AgentKind::Claude { self.claude_confirm(target).await?; }
        let lines = self.capture().await?;
        let verified = if self.point.agent == AgentKind::Claude {
            claude_choice(&lines, target) == Some(0)
        } else {
            lines == frame && selected_prompt(self.point.agent, &lines, target)
        };
        if !verified || self.steps()?.as_slice() != steps {
            return Err(http(409, "The rewind selection changed. Please try again."));
        }
        Ok(())
    }

    fn steps(&self) -> HubResult<Vec<String>> {
        let p = self.point;
        watchers().get(self.id, self.pane).rewind_inputs(&p.session_id, &p.message, &p.ts, p.tail.as_ref())
            .ok_or_else(|| http(409, "The conversation has changed. Review the latest messages before rewinding."))
    }

    async fn run(&self) -> HubResult<()> {
        let p = self.point;
        self.steps()?;
        let (result, first_screen) = futures_util::future::join(
            check_fork(self.id, self.pane, p.clone()), current_screen(self.id, self.pane)
        ).await;
        let result = result?;
        if result["canRewind"] != true {
            return Err(http(409, "Cannot rewind to this message. Select the first saved input of a turn."));
        }
        self.verify()?;
        let steps = self.steps()?;
        let target = steps.last().unwrap();
        let watcher = watchers().get(self.id, self.pane);
        let branch = if p.agent == AgentKind::Claude {
            Some(watcher.rewind_branch().ok_or_else(|| http(409, "Wait for Claude history to load."))?)
        } else { None };
        let ready = |s: &ScreenState| !s.working && s.prompt.is_none() && s.dialog.is_none() && s.input_visible == Some(true);
        let s = first_screen?;
        if !ready(&s) { return Err(http(409, "Wait for an idle input box before rewinding.")); }
        if let Some(d) = s.draft.as_deref().filter(|d| !d.is_empty()) {
            self.verify()?;
            clear_input(self.id, self.pane, d).await?;
            sleep(180).await;
            let cleared = current_screen(self.id, self.pane).await?;
            if !ready(&cleared) || nonempty(&cleared.draft) { return Err(http(409, "Please empty the terminal input first.")); }
        }
        if let Err(error) = self.navigate(&steps).await {
            if let Ok(lines) = self.capture().await {
                if picked(p.agent, &lines).is_some() || (p.agent == AgentKind::Codex && codex_browsing(&lines).is_some())
                    || (p.agent == AgentKind::Claude && claude_choice(&lines, target).is_some()) {
                    let _ = self.keys(&["Escape"]).await;
                }
            }
            return Err(error);
        }
        // Send the confirmed Enter once. For SSH, capture the first redraw
        // in the same round trip. Subsequent attempts are strictly read-only.
        let first = self.move_and_capture("Enter").await?;
        for poll in 0..34 {
            let screen = if poll == 0 && !first.is_empty() {
                let width = registry().find_pane(self.id, self.pane).and_then(|f| width_of(&f.pane));
                crate::hosts::registry::parse_host_screen(self.id, &first, width, p.agent)
            } else {
                sleep(match poll { 0 => 65, 1 => 90, _ => 150 }).await;
                current_screen(self.id, self.pane).await?
            };
            if ready(&screen) && (input_shown(&screen, target, true)
                || p.agent == AgentKind::Claude && screen.draft.as_deref().is_some_and(|d| restored_claude_paste(d, target))) {
                self.verify_restored().await?;
                if p.agent == AgentKind::Antigravity && p.message == "s0" {
                    watcher.remember_empty_agy(self.pid, &p.session_id, &p.ts);
                }
                if let Some((path, process, offset)) = branch {
                    // Claude's log may retain the old tail until the next send.
                    // The verified UUID disambiguates even identical prompt text.
                    branch::save_selection(&inyon_protocol::chat_key(self.id, self.pane), path, process, p.message.clone(), offset);
                    // transition::refresh reloads the verified selection once.
                }
                return Ok(());
            }
        }
        Err(http(409, "The terminal did not confirm the restored prompt. Check it before retrying."))
    }
}

pub async fn rewind_message(host_id: &str, pane_id: &str, point: ForkPoint) -> HubResult<()> {
    if point.edit.is_some() || point.after_reply || !point.also.is_empty() || !point.input_indices.is_empty() {
        return Err(http(400, "Choose one saved user input."));
    }
    let _guard = message_guard::acquire(host_id, pane_id)?;
    let (host, found) = agent_pane(host_id, pane_id)?;
    let pid = found.pane.agent.as_ref().filter(|a| a.state == AgentState::Idle)
        .ok_or_else(|| http(409, "Wait for the session to become idle."))?.pid;
    if typing_in_progress(host_id, pane_id) || is_driving(host_id, pane_id) { return Err(http(409, "Another terminal action is in progress.")); }
    let stop = start_driving(host_id, pane_id);
    let picker = Picker { host, id: host_id, pane: pane_id, pid, point: &point, until: now_ms() + 45_000 };
    let start = now_ms();
    let result = picker.run().await;
    let restored = now_ms();
    stop();
    nudge(host_id, pane_id);
    result?;
    if point.agent == AgentKind::Codex {
        registry().refresh_codex_rollout(host_id, pane_id, &point.session_id, pid).await?;
    }
    let refreshed = super::super::transition::refresh(host_id, pane_id, super::super::transition::RefreshOptions {
        agent: Some(point.agent), session: Some(point.session_id.clone()), rewound: true, ..Default::default()
    }).await?;
    if let inyon_protocol::ServerMsg::ChatReset { items, .. } = refreshed.reset {
        if items.iter().any(|i| matches!(i, inyon_protocol::ChatItem::User { uuid, ts, .. }
            if uuid == &point.message && ts == &point.ts)) {
            return Err(http(409, "The terminal restored the draft but the reader still has the previous history. Refresh to check."));
        }
    }
    crate::platform::console::log(&format!("[message-rewind] {host_id} {pane_id} restore={} refresh={}", restored - start, now_ms() - restored));
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_accepts_only_conversation_only_rewind() {
        let mut lines = ["Rewind Conversation (chat only)", "Workspace and artifact files are left untouched.",
            "> San Diego?", "Keyboard: ↑/↓ Navigate  enter Select  esc Cancel"].map(str::to_owned);
        assert_eq!(picked(AgentKind::Antigravity, &lines).as_deref(), Some("San Diego?"));
        lines[0] = "Rewind Conversation".into();
        assert!(picked(AgentKind::Antigravity, &lines).is_none());
    }

    #[test]
    fn claude_never_accepts_a_code_restore() {
        let mut lines = ["Confirm you want to restore the conversation to the point before you sent this message:",
            "  │ San Diego?", "  ❯ 1. Restore code and conversation", "    2. Restore conversation", "    3. Never mind"].map(str::to_owned);
        assert_eq!(claude_choice(&lines, "San Diego?"), Some(1));
        assert_eq!(claude_choice(&lines, "Another park?"), None);
        lines[3] = "  2. Restore code".into();
        assert_eq!(claude_choice(&lines, "San Diego?"), None);
        lines[2] = "  ❯ 1. Restore conversation".into();
        assert_eq!(claude_choice(&lines, "San Diego?"), Some(0));
    }

    #[test]
    fn claude_new_picker_checks_both_the_label_and_the_restore_mode() {
        let lines = ["Rewind", "Restore the code and/or conversation to the point before…",
            "  ❯ San Diego?", "↑/↓ to navigate · enter to continue · esc to cancel"].map(str::to_owned);
        assert_eq!(picked(AgentKind::Claude, &lines).as_deref(), Some("San Diego?"));
        let dialog = ["Rewind", "Restore to the point before you sent this message:",
            " │ San Diego?", "❯ 1. Restore conversation", "  2. Never mind"].map(str::to_owned);
        assert_eq!(claude_choice(&dialog, "San Diego?"), Some(0));
        assert_eq!(claude_choice(&dialog, "Which park?"), None);
    }

    #[test]
    fn restored_fold_checks_both_ends_delimiters_and_line_count() {
        let head = "Which San Diego park should I visit on Tuesday?";
        let tail = "Where can I catch the sunset in San Diego?";
        let draft = format!("<pasted_content id=\"a0\">\n{head}[...Truncated text #1 +2 lines...]{tail}\n</pasted_content id=\"a0\">");
        let expected = format!("{head}\nBalboa Park\n{tail}");
        assert!(restored_claude_paste(&draft, &expected));
        for wrong in [draft.replace("+2", "+1"), draft.replace("Tuesday", "Friday"),
                      draft.replace("sunset", "bus"), draft.replacen("a0", "b0", 1)] {
            assert!(!restored_claude_paste(&wrong, &expected));
        }
    }

    #[test]
    fn claude_long_prompt_restore_is_conversation_only() {
        let dialog = ["Rewind", "Restore the conversation to the point before you sent this message:",
            " │ San Diego?", " │ Day 1: Balboa Park…", "The code will be unchanged.",
            "❯ 1. Restore conversation", "  2. Never mind"].map(str::to_owned);
        assert_eq!(claude_choice(&dialog, "San Diego?\nDay 1: Balboa Park"), Some(0));
        assert_eq!(claude_choice(&dialog, "Which museum?"), None);
    }

    #[test]
    fn codex_requires_the_highlighted_suffix_of_a_clipped_selection() {
        let tail = "Day 179: Balboa Park and the San Diego waterfront.\nDay 180: La Jolla Cove and Mission Beach.";
        let mut lines: Vec<_> = tail.lines().map(|l| format!("  \x1b[7m{l}\x1b[0m")).collect();
        lines.extend(["• Balboa Park", "  Browsing transcript · ↑↓/jk scroll · ↵ rewind"].map(str::to_owned));
        let expected = format!("San Diego\n{tail}");
        assert!(selected_prompt(AgentKind::Codex, &lines, &expected));
        assert!(!selected_prompt(AgentKind::Codex, &lines, &format!("{expected} next")));
        lines[0] = lines[0].replace("\x1b[7m", "");
        assert!(!selected_prompt(AgentKind::Codex, &lines, &expected));
    }

    #[test]
    fn picker_checks_highlight_and_nonempty_labels() {
        let lines = ["Rewind", "Restore the code and/or conversation to the point before…",
            "  ❯ San Diego sunsets…", "    (current)", "  Enter to continue · Esc to cancel"].map(str::to_owned);
        let selected = picked(AgentKind::Claude, &lines).unwrap();
        assert!(label_matches(&selected, "San Diego sunsets near the beach"));
        assert!(!label_matches(&selected, "San Diego parks"));
        assert!(!label_matches("…", "San Diego?"));
        assert!(!label_matches("...", "San Diego?"));
        assert!(label_matches("Which San Diego beach is good for a sunset walk? One name is enough, no tools...",
            "Which San Diego beach is good for a sunset walk? One name is enough, no tools please."));
        assert!(!label_matches("San Diego... walk", "San Diego beach"));
    }
}
