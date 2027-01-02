# Zeod

A native workspace for your project folders, files, Git, and terminals. Written in Rust with GPUI, for Windows.

![File tree and an open source file on the Stone theme](assets/screenshots/stone.png)

## Download

Grab `Zeod-win-Setup.exe` from the [latest release](https://github.com/dev4st3d/zeod/releases/latest) and run it.

The installer isn't code-signed yet, so Windows SmartScreen may warn before it starts. Choose **More info**, then **Run anyway**.

Installed builds check GitHub Releases for updates, and restart only after you confirm.

## Features

- **Several projects at once.** Create new project folders inside your default projects directory or add existing folders; each keeps its own files, Git state, and terminals. Launch with `zeod <folder>` to jump straight to one.
- **One tab strip.** Edit text, view images, and review diffs next to your terminals. Middle-click to close, right-click for tab actions, or double-click a terminal tab to rename it.
- **Git built in.** Stage, commit, pull, push, create and switch branches, and browse history, with unified and split diffs.
- **Terminals that stay put.** Pick your default shell in Settings, `Ctrl+Click` URLs or project `file:line` paths in output, and get a quiet indicator when a background terminal rings the bell.
- **Antigravity.** With the AGY CLI installed, open an Antigravity tab to chat about your project. Paste screenshots with `Ctrl+V`, click a thumbnail to inspect it, and press `Esc` to return to your draft. Use `Shift+Enter` for a new line. Expand reasoning and tool calls to scroll through activity separately. Expand completed edits for short before-and-after excerpts from AGY. Open Git for the full workspace diff. Use `/settings` for session controls or `/permissions` to review rules.
- **Codex.** Install the [Codex CLI](https://developers.openai.com/codex/cli), make it available on PATH, and run `codex login` in your terminal. In Zeod, choose **+ → Codex** for a native project chat. Reference files with `@`, run `/` commands, paste screenshots with `Ctrl+V`, or queue follow-ups while a turn is running. Responses stream with full Markdown, syntax-highlighted code blocks, sortable tables, and expandable reasoning and tool activity. Model and reasoning controls use the installed CLI's reported catalog. Browse or press `Ctrl+K` to search project-scoped conversations; saved chats are shown directly from the CLI and resume read-only when you send another message. Press `Esc` or click **Stop** to interrupt a turn, and use **New chat** to start over. New chats are read-only by default; before sending a first message, use the access control to explicitly allow edits in this workspace for that chat. Choose **Auto** in the same menu to let Codex review and approve or deny elevated requests automatically. This keeps your selected workspace access level. Switch back to **Ask when needed** for manual approval.
- **Panes.** Show one to four at once and rearrange them by dragging.
- **Eleven themes**, unified terminal and Agentic font settings, Zeod-managed global and per-project `AGENTS.md` instructions, shell preferences, and searchable shortcuts in Settings.

Your theme, font, instructions, shell, shortcuts, window position, and layout stay on your machine. Zeod has no telemetry or analytics.

![Git history and a split diff on the Flint theme](assets/screenshots/flint.png)

![A project terminal on the Light theme](assets/screenshots/light.png)

### Zeod Instructions (`AGENTS.md`)

Open **Settings → Agentic** to maintain **Global** and **Per-Project** Zeod `AGENTS.md` instructions. Files are stored inside Zeod's own config directory so per-project tuning never dirties a repository's Git status, can be toggled on or paused independently, or opened directly in a Zeod editor tab. Enabled instructions are injected automatically into every Codex and Antigravity pane (including spawned workers) at lower precedence than repository `AGENTS.md` files.

### Agent capabilities

Open **+ → Capabilities** in a chat, type `/tools`, or use **Settings → Agentic → Capabilities** for the active project. Use `$` in an empty composer for skills and `@apps` in Codex for connectors. Choosing a skill or app prepares the draft for review. AGY lists commands advertised by the current session alongside local skill files.

- **MCP** accepts HTTPS endpoints, localhost HTTP endpoints and JSON argument arrays such as `["node","my-server.js"]`. Use the CLI for credentials. Pane-only servers apply on new and resumed chats until that pane closes. Provider changes can affect other projects. Only enable trusted servers and plugins.
- **Plugins** uses the native CLI. Codex can list available marketplace entries and refresh its Git marketplaces. AGY lists installed plugins and accepts `plugin@marketplace` for installation. On Windows management commands need a native executable. Reopen the pane after changing plugins.
- **Hooks** shows discovered hooks and reveals configuration files for editing. AGY agent selection restarts its worker. Codex custom agent files support a draft mention.

### Agent-to-agent orchestration (MCP)

Every top-level AGY and Codex tab in a project automatically connects to Zeod's built-in local `zeod` MCP server (bound strictly to `127.0.0.1` with a per-tab token revoked on close). Ask either model directly—no slash commands or manual forwarding—to collaborate with the other agent, spawn fresh workers, hold multi-turn reviews, or dispatch parallel tasks across tabs in the same project.

- **Parent tools** include `list_agents`, `list_agent_models`, `spawn_agent`, `send_message` (`wait=true` for back-and-forth conversation, `wait=false` for parallel work), `wait_for_agent`, `read_agent`, and `stop_agent`.
- **Worker models** come from each provider's live picker. Pass `model` and optional `reasoning_effort` IDs to `spawn_agent` or `send_message`. If the provider has no open chat, use `spawn_agent` to get its choices, then send the first message with the returned `id` as `agent_id`. Only the parent conversation can change its workers' settings. AGY lists efforts for the currently selected model. An unsupported choice blocks the prompt until the parent retries with valid IDs.
- **Delegated agents** appear in the parent conversation’s collapsible Agents list. Select a row to open its live chat, answer a request or queue a follow-up. Escape or a click on the backdrop returns to the parent while work continues. End session releases an idle agent. Closing the parent also closes its team after confirmation.
- **Autonomy and boundaries:** Spawned Codex workers default to workspace-write with Auto approval, and spawned AGY workers launch in auto mode. Workers stay scoped to the same project and do not receive the bridge server themselves, preventing recursive spawning. Only workers spawned by that parent can be closed automatically.

## Panes

Drag a tab, or a pane's title, over the pane area and an overlay previews what releasing will do. Releasing outside the pane area cancels.

- **Middle of a pane:** swap tabs. With a pane title focused, `Alt+Arrow` moves it.
- **Near a side:** open a column or row there.
- **A layout in the snap tray** at the top of the pane area: switch to that layout.
- **A divider:** drag to resize. With one focused, the arrow keys nudge it, and `Home` or a double-click evens out the panes.

The layout button at the right of the tab strip offers the same layouts from the keyboard. Dragging never closes a terminal, and each project remembers its own layout and pane sizes.

## Shortcuts

| Action | Keys |
| --- | --- |
| Add a project | `Ctrl+Shift+O` |
| New terminal | `Ctrl+Shift+T` or `` Ctrl+` `` |
| Close the active tab | `Ctrl+Shift+W` |
| Next / previous tab | `Ctrl+Tab` / `Ctrl+Shift+Tab` |
| Save the active file | `Ctrl+S` |
| Show or hide the sidebar | `Ctrl+Shift+B` |
| Settings | `Ctrl+,` |
| Copy / paste in the terminal | `Ctrl+Shift+C` / `Ctrl+Shift+V` |

Settings can replace the main shortcuts. Explorer and diff keys stay fixed.

### Editing and inspection

- **C++ and CMake:** C++ sources, headers, modules and inline/template files
  have syntax highlighting. CMake lists, scripts and templates highlight
  commands, variables, strings, and comments. Git diffs and Markdown code
  blocks use the same highlighting.
- **Automatic pairs:** In any text file, typing an opening parenthesis,
  bracket, brace, quote, or backtick inserts its closer when the context allows
  it. Type the matching closer to move past it, or press Backspace between an
  empty auto-inserted pair to remove both. Type an opener with text selected
  to wrap the selection. Paste and input-method composition are unchanged.
- **CUDA C++:** `.cu` and `.cuh` files highlight CUDA qualifiers, built-ins, and kernel launches. No CUDA toolkit is needed for highlighting.
- **Show whitespace:** select the dots-and-arrow button next to Wrap, or press `Alt+Shift+Z` in the editor. Spaces appear as dots and tabs as bars with an end cap, without changing the file.
- **Find overview:** `Ctrl+F` shows match locations beside the vertical scrollbar in a scrollable file. The current match is wider; use `F3` and `Shift+F3` to navigate.

### Copy and paste in terminals

- `Ctrl+C` copies the selection and clears it; with nothing selected, it interrupts as usual.
- `Ctrl+V` pastes text, or the paths of files copied in File Explorer. When the clipboard holds an image instead, the key goes to the program, which can attach it itself.
- Programs that draw their own screen, such as Claude Code, tmux, and Neovim, capture the mouse and copy their own selection, including over SSH. Hold `Shift` while dragging to select with Zeod instead.
- Copy never falls back to the whole screen. Use `Ctrl+Shift+A` to select all output first.

## Themes

Black, Light, Graphite, Charcoal, Flint, Stone, Slate, Moss, Kiln, Iris, and Umber. Pick one in Settings (`Ctrl+,`), and open files, diffs, and terminals update immediately.

## Build from source

You need Windows and stable Rust 1.88 or newer.

```powershell
cargo run --locked
```

For an optimized build, use `cargo build --release --locked`.

For a local offline Codex UI demonstration on Linux, put `scripts/codex-demo` first on PATH
and set `ZEOD_CODEX_DEMO=1` before starting a development build. The supplied fixture simulates
the app-server protocol, never runs tools, and is not used in normal sessions.

## Contributing

Zeod is a small one-person project, and I can't review pull requests properly right now, so they're closed for the moment. Bug reports and ideas are very welcome in [Issues](https://github.com/dev4st3d/zeod/issues). Thanks for understanding!

## License

MIT. See [LICENSE](LICENSE).
