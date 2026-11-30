use inyon_protocol::AgentKind;

use super::*;
use crate::test_support::{screen, screen_fixture};

fn reply(agent: &str, name: &str, kind: AgentKind) -> Option<ScreenReply> {
    screen_reply(&screen_fixture(agent, name), kind, Some(100))
}

#[test]
fn claude_macos_marker_streams_text_and_still_excludes_tools() {
    let frame = screen_fixture("claude", "reply-streaming-macos");
    assert!(!super::super::screen::parse_screen(&frame, Some(200), AgentKind::Claude).working);
    let r = screen_reply(&frame, AgentKind::Claude, Some(200)).unwrap();
    assert!(r.whole);
    assert!(r.text.starts_with("欠拟合——只学会了"), "{}", r.text);
    assert!(r.text.ends_with("17"), "{}", r.text);
    assert!(!r.text.contains("Thought for"));
    assert!(!r.text.contains("Ruminating"));
    assert!(!r.text.contains('⏺'));
    for marker in ["●", "⏺"] {
        for tool in [format!("{marker} Bash(ls)\n  ⎿ secret"), format!("{marker} \x1b[1mBash\x1b[22m")] {
            let frame = screen(&format!("❯ Show files\n\n{tool}\n\n✽ Working… (2s)\n\n────────────────────\n❯\n────────────────────"));
            assert_eq!(screen_reply(&frame, AgentKind::Claude, Some(80)), None);
        }
    }
}

#[test]
fn claude_continues_a_known_reply_after_its_marker_scrolls_away() {
    let frame = screen("  A sufficiently long paragraph already seen in the previous frame.\n\n  The next paragraph is still arriving.\n\n────────────────────\n❯\n────────────────────");
    assert_eq!(screen_reply(&frame, AgentKind::Claude, Some(100)), None);
    let reply = continued_screen_reply(&frame, AgentKind::Claude, Some(100), true).unwrap();
    assert!(!reply.whole);
    let before = "The opening paragraph.\n\nA sufficiently long paragraph already seen in the previous frame.";
    assert_eq!(carry_on(before, &reply.text), format!("{before}\n\nThe next paragraph is still arriving."));
    // A known text reply does not turn a following tool's output into more text.
    let tool = screen("⏺ Bash(ls)\n  ⎿ secret\n\n────────────────────\n❯\n────────────────────");
    assert_eq!(continued_screen_reply(&tool, AgentKind::Claude, Some(100), true), None);
}

#[test]
fn claude_streams_its_reply_under_your_prompt() {
    let r = reply("claude", "reply-streaming", AgentKind::Claude).unwrap();
    assert!(r.whole);
    assert!(r.text.starts_with("Tea likely began in southwestern China, where people chewed or boiled wild leaves. A legend credits"), "{}", r.text);
    // the spinner under it isn't part of it
    assert!(!r.text.contains("Julienning") && !r.text.contains('\n'), "{}", r.text);
}

#[test]
fn claude_keeps_paragraphs_and_leaves_out_the_token_count() {
    let r = reply("claude", "reply-long", AgentKind::Claude).unwrap();
    let paragraphs: Vec<&str> = r.text.split("\n\n").collect();
    assert_eq!(paragraphs.len(), 5, "{}", r.text);
    assert!(paragraphs[1].starts_with("During the Tang and Song dynasties"));
    assert!(paragraphs[4].starts_with("In the 1800s, Britain broke"));
    assert!(!r.text.contains("tokens"));
}

#[test]
fn nothing_while_it_only_thinks() {
    assert_eq!(reply("claude", "reply-thinking", AgentKind::Claude), None);
    assert_eq!(reply("copilot", "reply-thinking", AgentKind::Copilot), None);
}

#[test]
fn copilot_streams_after_its_thinking_row() {
    let r = reply("copilot", "reply-streaming", AgentKind::Copilot).unwrap();
    assert!(r.whole);
    assert!(r.text.starts_with("Tea originated in ancient China, where legend credits Emperor Shen Nong"), "{}", r.text);
    assert!(r.text.ends_with("Tea spread from China to Japan, Korea, and other parts of"), "{}", r.text);
    assert!(!r.text.contains("Session:") && !r.text.contains("Thinking"));
}

#[test]
fn copilots_finished_reply_keeps_its_bullets_and_not_the_notice_after_it() {
    let r = reply("copilot", "reply-done", AgentKind::Copilot);
    // a notice row after the reply ends the run: there's no reply being written
    assert_eq!(r, None, "{r:?}");
}

#[test]
fn antigravity_text_has_no_mark() {
    let r = reply("antigravity", "reply-streaming", AgentKind::Antigravity).unwrap();
    assert!(r.whole);
    assert!(r.text.starts_with("According to legend, the story of tea began in ancient China"), "{}", r.text);
    assert!(!r.text.contains("Generating") && !r.text.contains("bulleted list of tea types"), "{}", r.text);
}

#[test]
fn antigravity_scrolled_past_its_prompt_carries_on() {
    let r = reply("antigravity", "reply-scrolled", AgentKind::Antigravity).unwrap();
    assert!(!r.whole);
    assert!(r.text.contains("- Green Tea: Minimally processed and unoxidized"), "{}", r.text);
    let before = reply("antigravity", "reply-streaming", AgentKind::Antigravity).unwrap().text;
    let earlier = "According to legend, the story of tea began in ancient China around 2737 BCE when Emperor Shennong, known as the divine farmer, was resting beneath a wild tree.\n\nOver subsequent centuries, tea evolved from a medicinal tonic into a refined cultural ritual. By the seventeenth century, maritime trade brought tea to European shores via Dutch and";
    let now = "By the seventeenth century, maritime trade brought tea to European shores via Dutch and Portuguese merchants.";
    assert_eq!(carry_on(earlier, now), format!("{}{now}", &earlier[..earlier.find("By the seventeenth").unwrap()]));
    // nothing in common: what's on screen now
    assert_eq!(carry_on(&before, "Something else entirely, long enough to compare."), "Something else entirely, long enough to compare.");
}

#[test]
fn codex_settings_are_not_read_as_a_reply() {
    assert_eq!(screen_reply(&screen_fixture("codex", "reasoning"), AgentKind::Codex, None), None);
}

#[test]
fn codex_streams_partial_text_without_a_daemon_and_keeps_markdown() {
    let first = screen("› Explain the change\n\n\x1b[2m• \x1b[0mThe reply is arriv\n\n◦ Working (2s • esc to interrupt)\n  └ Tip: shortcuts\n\n› Ask Codex to do anything\n  GPT-6");
    let read = screen_reply(&first, AgentKind::Codex, Some(120)).unwrap();
    assert_eq!(read.text, "The reply is arriv");
    assert!(read.whole);
    let next = screen("› Explain the change\n\n• The reply is arriving now.\n\n  1. First step\n  2. Second step\n\n• Working (3s • esc to interrupt)\n\n› Ask Codex to do anything");
    assert_eq!(screen_reply(&next, AgentKind::Codex, Some(120)).unwrap().text, "The reply is arriving now.\n\n1. First step\n2. Second step");
    // A long response may scroll its bullet away; the watcher only accepts this if it saw the start.
    let scrolled = screen("  The reply is arriving now.\n  It continues here.\n\n• Working (4s • esc to interrupt)\n\n›");
    let read = screen_reply(&scrolled, AgentKind::Codex, Some(120)).unwrap();
    assert!(!read.whole);
    assert_eq!(read.text, "The reply is arriving now.\nIt continues here.");
}

#[test]
fn codex_streams_while_its_spinner_is_hidden_during_token_output() {
    let frame = screen_fixture("codex", "reply-streaming-no-spinner");
    let r = screen_reply(&frame, AgentKind::Codex, Some(120)).unwrap();
    assert!(r.whole);
    assert_eq!(r.text, "Mac 的流式验证还没通过：刚才没有看到预期的实时消息。我正在对照");
    let idle: Vec<String> = frame.into_iter().filter(|l| !l.contains("to queue message")).collect();
    assert_eq!(screen_reply(&idle, AgentKind::Codex, Some(120)), None);
}

#[test]
fn codex_tools_prompts_and_status_are_never_streamed_as_assistant_text() {
    for body in [
        "• Earlier reply\n\n• Ran echo secret\n  └ secret",
        "\x1b[2m•\x1b[0m \x1b[1mExplored\x1b[0m",
        "• Updated Plan\n  └ next step",
        "\x1b[2m•\x1b[0m \x1b[1mUsed computer\x1b[0m",
        "• Queued follow-up inputs\n  ↳ later",
        "› A long prompt\n  with wrapped text",
    ] {
        let s = screen(&format!("{body}\n\n• Working (2s • esc to interrupt)\n\n› Ask Codex to do anything"));
        assert_eq!(screen_reply(&s, AgentKind::Codex, Some(120)), None, "{body}");
    }
    assert_eq!(reply("codex", "working-empty", AgentKind::Codex), None);
    assert_eq!(reply("codex", "working-tip", AgentKind::Codex), None);
}

#[test]
fn recorded_paragraphs_leave_the_live_text() {
    let live = "Tea likely began in **southwestern** China, where people chewed or boiled wild leaves.\n\nDuring the Tang and Song dynasties, tea was pressed into bricks.";
    let record = "Tea likely began in southwestern China, where people chewed or boiled wild leaves. A legend";
    assert_eq!(unrecorded(live, &[record]), "During the Tang and Song dynasties, tea was pressed into bricks.");
    assert_eq!(unrecorded(live, &[]), live);
    assert_eq!(unrecorded(live, &[record, "During the Tang and Song dynasties, tea was pressed into bricks or cakes"]), "");
}

#[test]
fn a_folded_thought_isnt_part_of_antigravitys_reply() {
    let mut lines = screen_fixture("antigravity", "reply-streaming");
    let at = lines.iter().position(|l| l.contains("According")).unwrap();
    lines.insert(at, String::new());
    lines.insert(at, "  ▸ Thought for 7s".into());
    let r = screen_reply(&lines, AgentKind::Antigravity, Some(100)).unwrap();
    assert!(r.text.starts_with("According to legend"), "{}", r.text);
}

#[test]
fn antigravity_compact_tools_and_thoughts_never_become_live_prose() {
    for marker in ["○", "●", "▸"] {
        for body in ["Thought for 2s (Checking a walking route)", "Running (cat waterfront.txt) (ctrl+o to expand)", "Ran 2 commands (cat waterfront.txt ×2)"] {
            let head = format!("────────────────────\n> Plan an afternoon walk\n\n  I prefer the waterfront.\n{marker} {body}\n");
            let footer = "\n⣷  Generating...\n────────────────────\n>\n────────────────────\n? for shortcuts    auto · Gemini 4 Neon · high";
            let frame = screen(&format!("{head}{footer}"));
            assert_eq!(screen_reply(&frame, AgentKind::Antigravity, Some(100)), None);
            let frame = screen(&format!("{head}\n  Start at the waterfront and walk toward the park.\n{footer}"));
            let reply = screen_reply(&frame, AgentKind::Antigravity, Some(100)).unwrap();
            assert!(reply.whole);
            assert_eq!(reply.text.trim(), "Start at the waterfront and walk toward the park.");
        }
    }
}

#[test]
fn the_end_of_a_prompt_left_at_the_top_isnt_carried_on() {
    let before = "The story of coffee begins in the ancient coffee forests of the Ethiopian plateau, where a goat herder named Kaldi noticed.";
    let now = "bulleted list of coffee drinks.\n\nforests of the Ethiopian plateau, where a goat herder named Kaldi noticed. Legend says more.";
    assert_eq!(
        carry_on(before, now),
        "The story of coffee begins in the ancient coffee forests of the Ethiopian plateau, where a goat herder named Kaldi noticed. Legend says more."
    );
}

#[test]
fn a_paragraph_the_last_read_caught_half_written_still_carries_on() {
    let before = "The opening paragraph, scrolled away by now.\n\nBy the seventeenth century, mar";
    let now = "By the seventeenth century, maritime trade brought tea to Europe.";
    assert_eq!(carry_on(before, now), "The opening paragraph, scrolled away by now.\n\nBy the seventeenth century, maritime trade brought tea to Europe.");
    // a start that only looks alike isn't taken
    assert_eq!(carry_on("Earlier text.\n\nBy the seventeenth century, few", now), now);
}

/// Ghostex #252: chat lost the leading indent of a reply's lines. The live copy takes off only the
/// indent every row shares, so a nested list and a code sample keep theirs.
#[test]
fn a_reply_keeps_the_indent_of_its_nested_lines() {
    let rule = "─".repeat(100);
    let lines: Vec<String> = ["❯ show me", "", "● Steps:", "  - build", "    - with --release", "  - test", "", "  fn main() {", "      run();", "  }", "", &rule, "❯ ", &rule]
        .map(str::to_owned)
        .to_vec();
    let r = screen_reply(&lines, AgentKind::Claude, Some(100)).unwrap();
    assert_eq!(r.text, "Steps:\n- build\n  - with --release\n- test\n\nfn main() {\n    run();\n}");
}

/// Claude Code blinks the dot of a command while it runs. With the dot off, the command row read as
/// the reply going on, so the chat showed the command and its output as the reply, then dropped it
/// when the dot came back, over and over.
#[test]
fn a_running_commands_blinking_dot_doesnt_make_it_part_of_the_reply() {
    let on = reply("claude", "reply-before-tool-dot-on", AgentKind::Claude);
    let off = reply("claude", "reply-before-tool-dot-off", AgentKind::Claude);
    assert_eq!(on, None, "{on:?}");
    assert_eq!(off, on, "{off:?}");
    // a reply's own paragraph that opens in bold still reads as the reply
    let bold = screen(&format!("{}\n\n● Done.\n\n  \x1b[1mTests:\x1b[0m all pass.\n\n{}\n❯ \n{}", "❯ check it", "─".repeat(40), "─".repeat(40)));
    assert_eq!(screen_reply(&bold, AgentKind::Claude, Some(100)).map(|r| r.text), Some("Done.\n\nTests: all pass.".into()));
}

/// For a moment a command's row is only its name (`● Bash`), and the spinner's sign can be `*`:
/// the chat showed "Bash", the spinner and a tip as the reply, then dropped them. Captured from
/// Claude Code on Windows, two frames apart.
#[test]
fn a_tool_name_before_its_arguments_isnt_the_reply() {
    assert_eq!(reply("claude", "tool-name-before-args", AgentKind::Claude), None);
    assert_eq!(reply("claude", "tool-name-before-args-star-spinner", AgentKind::Claude), None);
    // a one-word reply isn't bold, so it stays the reply
    let rule = "─".repeat(40);
    let word = screen(&format!("❯ ok?\n\n\x1b[0m●\x1b[0m Yes\n\n{rule}\n❯ \n{rule}"));
    assert_eq!(screen_reply(&word, AgentKind::Claude, Some(100)).map(|r| r.text), Some("Yes".into()));
    // nor a reply that opens with a bold word on a row of its own
    let heading = screen(&format!("❯ sum up\n\n\x1b[0m●\x1b[0m \x1b[1mSummary\x1b[0m\n  All tests pass.\n\n{rule}\n❯ \n{rule}"));
    assert_eq!(screen_reply(&heading, AgentKind::Claude, Some(100)).map(|r| r.text), Some("Summary\nAll tests pass.".into()));
    // the name alone with its dot blinked off is still the tool's row
    let off = screen(&format!("❯ run it\n\n\x1b[0m  \x1b[0;1mBash\x1b[0m\n\n\x1b[0;91m*\x1b[0m \x1b[0;91mHatching… \x1b[0;90m(1s)\x1b[0m\n{rule}\n❯ \n{rule}"));
    assert_eq!(screen_reply(&off, AgentKind::Claude, Some(100)), None);
    // and a Markdown bullet with a time in it, drawn plain, isn't the spinner
    let bullet = screen(&format!("❯ list\n\n● Next:\n\n\x1b[0m* Waiting… (10s)\n\n{rule}\n❯ \n{rule}"));
    assert_eq!(screen_reply(&bullet, AgentKind::Claude, Some(100)).map(|r| r.text), Some("Next:\n\n* Waiting… (10s)".into()));
}
