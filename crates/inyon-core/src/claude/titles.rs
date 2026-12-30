//! Read a conversation's persisted name even when nobody has opened its Chat.
use crate::hosts::host::shq;

#[derive(Clone)]
pub struct CachedTitle {
    pub path: String,
    pub session: String,
    pub title: Option<String>,
    pub at: u64,
}

/// Claude copies custom titles into a /clear child. Those are not a new rename.
/// Keep this provenance with the read cursor so repeated saves cannot revive it.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TitleState {
    pub cleared: bool,
    pub inherited: Option<String>,
    pub custom: Option<String>,
    pub generated: Option<String>,
    pub prompt: Option<String>,
}

impl TitleState {
    pub fn apply(&mut self, e: &serde_json::Value) {
        if e.get("isSidechain").and_then(|v| v.as_bool()) == Some(true) { return; }
        let text = |key: &str| e.get(key).and_then(|v| v.as_str())
            .map(crate::features::conversations::one_line).filter(|s| !s.is_empty());
        match e.get("type").and_then(|v| v.as_str()) {
            Some("derived-from") if !self.cleared && e.get("sessions").and_then(|v| v.as_array())
                .is_some_and(|xs| xs.iter().any(|x| x.get("type").and_then(|v| v.as_str()) == Some("claude_code_session")
                    && x.get("via").and_then(|v| v.as_str()) == Some("clear"))) => {
                self.cleared = true;
                self.inherited = self.custom.take();
                self.generated = None;
                self.prompt = None;
            }
            Some("custom-title") => {
                let title = text("customTitle");
                if !self.cleared || title != self.inherited {
                    if title.is_some() { self.inherited = None; }
                    self.custom = title;
                }
            }
            Some("ai-title") => self.generated = text("aiTitle"),
            Some("user") if e.get("isMeta").and_then(|v| v.as_bool()) != Some(true) => {
                let content = &e["message"]["content"];
                let words = if let Some(s) = content.as_str() { s.to_owned() }
                else if let Some(blocks) = content.as_array() {
                    if blocks.iter().any(|b| b["type"].as_str() == Some("tool_result")) { return; }
                    blocks.iter().filter(|b| b["type"].as_str() == Some("text"))
                        .filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n")
                } else { return; };
                // An explicit rename may intentionally reuse the inherited name.
                if words.trim_start().starts_with("<command-name>/rename</command-name>") {
                    if let Some(c) = crate::re!(r"<command-args>([\s\S]*?)</command-args>").captures(&words) {
                        let name = crate::features::conversations::one_line(&c[1]);
                        if !name.is_empty() { self.inherited = None; self.custom = Some(name); }
                    }
                    return;
                }
                if self.prompt.is_some() || words.trim_start().starts_with('<') && !words.trim_start().starts_with("<pasted_content") { return; }
                let body = words.split("\nAttached files:").next().unwrap_or(&words);
                self.prompt = Some(crate::features::conversations::one_line(body)).filter(|s| !s.is_empty());
            }
            _ => {}
        }
    }

    /// Some("") deliberately blocks a stale terminal title for an empty clear child.
    pub fn display(&self) -> Option<String> {
        self.custom.clone().or_else(|| self.generated.clone())
            .or_else(|| self.cleared.then(|| self.prompt.clone().unwrap_or_default()))
    }
}

const PROJECT: &str = include_str!("titles.py");

/// Bounded local projection: only naming metadata and a short first prompt cross SSH.
pub fn command(path: &str) -> String { read_command(path, None) }

pub fn prefix_command(path: &str, end: u64) -> String { read_command(path, Some(end)) }

fn read_command(path: &str, end: Option<u64>) -> String {
    format!("_inyon_python=; for _inyon_candidate in python3 python; do if \"$_inyon_candidate\" -c 'import sys; sys.exit(sys.version_info[0] != 3)' </dev/null >/dev/null 2>&1; then _inyon_python=$_inyon_candidate; break; fi; done; [ -n \"$_inyon_python\" ] && \"$_inyon_python\" -c {} {} {}",
        shq(PROJECT), shq(path), end.map(|n| n.to_string()).unwrap_or_else(|| "all".into()))
}

pub(crate) fn history_script() -> Vec<u8> {
    let reader = PROJECT.split("if __name__").next().unwrap();
    format!("{reader}\n{}", include_str!("past_titles.py")).into_bytes()
}

pub fn parse(text: &str, session: &str) -> Option<String> {
    parse_state(text, session).display()
}

pub(crate) fn parse_state(text: &str, session: &str) -> TitleState {
    let mut state = TitleState::default();
    for line in text.lines() {
        let Ok(e) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if e.get("sessionId").and_then(|x| x.as_str()).is_some_and(|id| id != session) { continue; }
        state.apply(&e);
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_current_conversation_metadata_names_the_session() {
        let text = concat!(
            "{\"type\":\"ai-title\",\"aiTitle\":\"Explain training data\"}\n",
            "{\"type\":\"custom-title\",\"customTitle\":\"My notes\",\"sessionId\":\"current\"}\n",
            "{\"type\":\"ai-title\",\"aiTitle\":\"New generated title\"}\n",
            "{\"type\":\"custom-title\",\"customTitle\":\"Other pane\",\"sessionId\":\"other\"}\n",
            "{\"type\":\"assistant\",\"customTitle\":\"Quoted title\"}\n");
        assert_eq!(parse(text, "current").as_deref(), Some("My notes"));
        assert_eq!(parse(&(text.to_owned()+"{\"type\":\"custom-title\",\"customTitle\":\"\"}\n"), "current").as_deref(), Some("New generated title"));
        assert_eq!(parse("", "current"), None);
    }
    #[test]
    fn clear_child_ignores_inherited_titles_but_resume_and_fork_preserve_them() {
        use serde_json::json;
        for via in ["clear", "fork", "resume"] {
            let mut state = TitleState::default();
            state.apply(&json!({"type":"custom-title","customTitle":"Balboa Park"}));
            state.apply(&json!({"type":"derived-from","sessions":[{"type":"claude_code_session","via":via}]}));
            if via == "clear" { assert_eq!(state.display().as_deref(), Some("")); }
            state.apply(&json!({"type":"user","message":{"content":"<command-name>/clear</command-name>"}}));
            state.apply(&json!({"type":"user","message":{"content":"<pasted_content>San Diego weather?\nAttached files:\n/private/file</pasted_content>"}}));
            state.apply(&json!({"type":"custom-title","customTitle":"Balboa Park"}));
            assert_eq!(state.display().as_deref(), Some(if via == "clear" { "San Diego weather?" } else { "Balboa Park" }));
            // A persisted cursor must retain the provenance, including across repeated saves.
            let mut restored: TitleState = serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
            restored.apply(&json!({"type":"custom-title","customTitle":"Balboa Park"}));
            assert_eq!(restored.display(), state.display());
            restored.apply(&json!({"type":"custom-title","customTitle":"La Jolla walk"}));
            assert_eq!(restored.display().as_deref(), Some("La Jolla walk"));
            restored.apply(&json!({"type":"custom-title","customTitle":"Balboa Park"}));
            assert_eq!(restored.display().as_deref(), Some("Balboa Park"));
        }
    }

    #[test]
    fn explicit_rename_can_reuse_the_inherited_name_and_quotes_cannot_rename() {
        use serde_json::json;
        let mut state = TitleState::default();
        state.apply(&json!({"type":"custom-title","customTitle":"Balboa Park"}));
        state.apply(&json!({"type":"derived-from","sessions":[{"type":"claude_code_session","via":"clear"}]}));
        state.apply(&json!({"type":"assistant","message":{"content":"<command-name>/rename</command-name><command-args>wrong</command-args>"}}));
        state.apply(&json!({"type":"user","isMeta":true,"message":{"content":"generated reminder"}}));
        assert_eq!(state.display().as_deref(), Some(""));
        state.apply(&json!({"type":"user","message":{"content":"<command-name>/rename</command-name><command-args>Balboa Park</command-args>"}}));
        assert_eq!(state.display().as_deref(), Some("Balboa Park"));
    }

}
