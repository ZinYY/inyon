# Devin conversations

On a connected Unix machine, open **Overview → machine → Devin conversations**
or **Machines → machine → Devin conversations**. The desktop sidebar also has
**Devin conversations** under each machine. Both entries remain available when
no CLI is running; Overview's Working/Idle filters do not hide saved history.
Every connected machine with Devin installed gets its own library and handoff,
including multiple Macs in the same Hub.
Python 3, tmux and Devin CLI must be installed on that machine.
Existing Devin terminal links and their Chat tab also open the saved conversation,
identified by its native writer lock rather than its title or working directory.

The list reads the native Devin session database, including Desktop App sessions,
without creating or resuming an agent. History follows the selected message
branch and explicit compaction references. Only displayable conversation fields
are sent to the browser. The database is opened read-only.

When sending, Inyon finds the process holding that exact session's native lock.
If the process belongs to an existing tmux pane, that CLI is reused, including
manually started CLIs and sessions left from an earlier Inyon run. Directory and
title matching are never used to choose a conversation.

Otherwise Inyon starts `devin --resume <session-id>` in a visible tmux session
named `devin-<conversation title>` (Unicode, spaces and parentheses are preserved;
duplicate titles get a short ID suffix). The supported CLI currently offers **Force open**
as an interactive choice rather than a global `--force` flag. Inyon selects that
choice only after validating the displayed session and owner PID and checking
that the previous turn has finished. Native Force open terminates the former
Agent process, so other conversations held by that process must also be idle.
Unknown status, unfinished turns, questions, approvals and existing input drafts
block new messages. Complete those interactions in Devin or its terminal.

The CLI stays running in tmux. The Chat header shows its name and links to its
terminal. Exit it manually when returning to the App; Inyon observes release of
the native lock and returns to reading saved history. Reopen the conversation in
the App to reload its latest messages. Avoid sending from App and CLI together.

The chat shares the existing message, header and composer presentation components
with Codex; unsupported controls are omitted. Saved messages update incrementally. While a CLI is generating, a bounded **Live
terminal preview** shows its changing screen; the completed native history is
the canonical chat. Reading an App-only session shows updates as Devin saves
them and does not promise token-by-token App streaming. Long messages are folded
for rendering, while copying preserves their full text. Earlier messages load
into the view in groups of 80.

Only reading and plain-text sending are supported here. Answer questions and
approvals in the native terminal. Slash commands, shell commands, rewind, clear,
stop, attachments and model changes are not Chat controls in this first version.
Sends use a per-machine dispatch lock and persistent request receipts; an
uncertain delivery is not automatically submitted again. The reader never
changes App startup or ACP configuration.

History records for assistant text and tools share one chat turn, with one timestamp at the end. Invalid history responses preserve the last valid history, cursor and draft while retrying. Ending the owning tmux session ends CLI takeover; reads continue from saved history, and another CLI is started only when a new message is explicitly sent.

An open Terminal view releases its temporary tmux link when the original session is closed, so it cannot keep a handoff CLI alive after that session ends. Session renames and temporary disconnects do not trigger this cleanup.

Loading earlier history preserves the visible native message and its offset, including when earlier records extend an existing assistant turn. Saved text remains folded and history is loaded in batches; whole-turn estimated heights are not used.

The shared Chat renderer supports GFM tables and TeX formulas with dollar or backslash delimiters. Math rendering and its fonts load on demand from the same Inyon server. Code spans and code fences keep their literal contents.

Native tmux activity observers use `no-output` and format subscriptions, so terminal
redraws never cross SSH just to signal activity. Notifications are coalesced by
tmux to at most once per pane per second; an explicitly opened Terminal still
receives its normal output. PSmux keeps its existing Windows transport.

The history reader caches old native nodes and fetches only new nodes and the
active tail, including fork and compaction references. Busy conversations check
once per second, idle conversations once every three seconds. The live screen
preview is capped at 4,000 characters. Browser requests wait for a changed version
for up to eight seconds instead of repeatedly downloading unchanged responses.
Readers stop after their last viewer expires, and a closed SSH input terminates
the remote reader even when it has no output to write.

Native summary nodes also link to the previous conversation head through
`summarized_from`. History follows that chain as well as copied-node compaction
links, so summarizing context does not hide older saved turns. Only explicit
links within the selected session are followed; unrelated forks are excluded.

## Native conversations and notifications

On connected Macs, the sidebar and Overview now expose **Native conversations**.
This read-only page shows active Devin, Codex and Antigravity conversations and
up to 30 recent completion notices per machine. The Apple icon follows the theme.
Cards and history entries explain that native conversations must be operated on
the computer; completion notifications open the Hub overview. Existing direct
Devin chat URLs remain available for previously opened terminal handoffs.

The Hub owns one passive observer through each Mac's existing SSH transport.
It reads Devin's selected message branch, Codex's turn history and native writer
locks, and Antigravity's summary/step records and presence locks. It never attaches
to a terminal, writes an agent database, resumes an agent, or installs hooks.
Current snapshots recover already-running work after reconnect; observing a start
event is not required. An absent writer, failed read or interrupted turn is never
successful completion. Antigravity background work keeps a conversation active.

Live checks run every two seconds, idle checks every five seconds. Startup reads
are bounded and subsequent transcript reads are incremental. Only changed rows,
removals and a 30-second heartbeat cross SSH. Native identities reconcile with
terminal panes so the phone does not count both. Completion identities and the
last 30 notices are persisted by the Hub; first discovery does not alert old
history, and reconnect does not replay the same completion.

The Native conversations menu mutes that machine's native notices and live capsule
activity in all channels. This preference is separate from machine/session mute;
machine mute takes precedence. The Android wrapper only renders the Hub's filtered
native snapshot and notification title/preview; it does not poll agent stores.
