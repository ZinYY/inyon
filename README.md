<p align="center"><img src="apps/web/public/icon.svg" width="88" height="88" alt="Inyon"></p>

<h1 align="center">Inyon — Modified Edition</h1>

<p align="center">
  A fork of Inyon maintained by ZinYY, focused on reliable remote sessions,<br>
  better chat rendering and unified notifications across desktop and Android.
</p>

<p align="center">
  <a href="https://github.com/ZinYY/inyon/releases/latest"><img src="https://img.shields.io/github/v/release/ZinYY/inyon" alt="Latest release"></a>
  <a href="https://github.com/ZinYY/inyon/actions/workflows/private-hub.yml"><img src="https://github.com/ZinYY/inyon/actions/workflows/private-hub.yml/badge.svg" alt="Hub and Windows build"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/ZinYY/inyon" alt="MIT license"></a>
</p>

<p align="center">
  <a href="https://github.com/ZinYY/inyon/releases/latest">Download</a> ·
  <a href="https://github.com/ZinYY/inyon/releases">Releases</a> ·
  <a href="https://github.com/ZinYY/inyon/issues">Issues</a> ·
  <a href="https://github.com/ZinYY/inyon-hub-apk">Android client</a>
</p>

Inyon lets you read, answer and steer coding agents running on your own computers
from a browser or phone. This fork extends the original project with improvements
for everyday use across Linux, macOS and Windows.

## Improvements in this fork

- **Remote connections:** more resilient SSH and Windows PSmux handling, incremental
  updates and compression to reduce bandwidth and unnecessary work.
- **Chat reliability:** improved history loading, session identification and
  send/clear/resume handling, with input protection while conversations refresh.
- **Rendering and status:** better Markdown, tables, formulas, tool calls and
  background-task tracking for Claude Code, Codex and Antigravity; improved Codex
  side-conversation, model and effort displays.
- **Native conversations:** read-only monitoring of native Devin, Codex and
  Antigravity conversations on macOS, with working status and completion previews.
  Conversations already represented in tmux are excluded from the native feed.
- **Notifications:** Hub-managed delivery and replay, session and machine muting,
  and consistent titles across web, browser push and Android. Machine online/offline
  changes update the UI without sending alerts.
- **Interface and Android:** recent-session navigation, a collapsible sidebar and
  compact tool groups, plus a separate lightweight Android client with background
  monitoring and live-status notifications on supported devices.

## Get started

1. Download this fork from [ZinYY/inyon Releases](https://github.com/ZinYY/inyon/releases/latest).
   Current release assets include the Linux x64 Hub and Windows x64 executable,
   together with checksums and a signed checksum manifest.
2. Run the Hub on an always-on computer and connect your agent machines. See the
   [Hub guide](site/docs/hub.md) and [machine setup](site/docs/machines.md).
3. Open the Hub in a browser, or build the companion app from
   [ZinYY/inyon-hub-apk](https://github.com/ZinYY/inyon-hub-apk).
   That repository contains source and build instructions, not prebuilt APKs.

The original `inyon.tech` installers and `@abhash-chakraborty/inyon` npm package
install the upstream project, not this fork. Some inherited setup documentation
and container templates still describe those upstream distribution paths.

## Development

```sh
git clone https://github.com/ZinYY/inyon.git
cd inyon
bun install
bun dev:hub
# In another terminal:
bun dev:web
```

Requires Rust, Bun and tmux. See [CONTRIBUTING.md](CONTRIBUTING.md) for build and test
commands, and [SECURITY.md](SECURITY.md) for the security model. Inherited guides
live in [site/docs](site/docs); fork-specific behavior is summarized above.

## Credits and license

Based on [Inyon by Abhash Chakraborty](https://github.com/Abhash-Chakraborty/inyon).
Original authorship and copyright notices are preserved. This is an independently
maintained fork.

MIT — see [LICENSE](LICENSE). Third-party names and logos belong to their owners;
see [NOTICE.md](NOTICE.md).
