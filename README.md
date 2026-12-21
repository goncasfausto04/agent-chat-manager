# Agent Chat Manager

A small Linux app for cleaning up the chats and memories your coding assistants leave behind.

- **Chats** from Claude Code (terminal, VS Code, desktop app), Codex, OpenCode and Antigravity, in one list.
  Open, rename or delete them, one at a time or many at once.
- **Memories**: Claude Code's per-project memories and OpenCode's global rules (`AGENTS.md`).
  Edit them in a simple form, write new ones, or delete several at once.
- **Trash**: nothing is deleted straight away. Everything goes to a trash you can restore from,
  and there's an **Undo** right after you delete.

Antigravity's own files can't be edited safely, so its chats can only be hidden or renamed.
Codex and Antigravity renames and hides are kept by this app and don't change their files.

## Install

Grab `agent-chat-manager` from the [latest release](../../releases/latest), put it somewhere like `~/Applications`, and open it:

```sh
chmod +x agent-chat-manager
./agent-chat-manager
```

The first time it runs, it adds **Agent Chat Manager** to your app menu, so you can open or pin it from there.
It needs WebKitGTK 4.1, which most desktops already have (`webkit2gtk-4.1` on Arch, `webkit2gtk4.1` on Fedora, `libwebkit2gtk-4.1-0` on Debian/Ubuntu).

To remove it from the menu, run `./agent-chat-manager --uninstall`, then delete the file.

## Updates

**Check for updates**, at the bottom left, looks at this repository's latest GitHub release. It also checks quietly at launch. No chat data is sent.
An update is checked against GitHub's SHA-256 digest before it replaces the app. The old copy is kept next to it as `agent-chat-manager.previous`.

Version 1.x was a Python app. Its updater can't install 2.0, so download 2.0 by hand once.
Your trash and saved titles carry over.

## Selecting

Click a checkbox, or Ctrl-click a row, to select it. Shift-click selects a range. A plain click opens the chat or memory.

| Key | Action |
| --- | --- |
| `/` | Search |
| `Ctrl+A` | Select everything in the list |
| `Delete` | Delete the selection |
| `Esc` | Clear the selection or close a dialog |
| `Ctrl+S` | Save a memory |

## How it works

- **Claude Code**: deleting a chat moves its `.jsonl` transcript, its folder (tool outputs, subagent logs) and its `~/.claude/file-history/<id>` snapshots to the trash.
  Renaming appends a `custom-title` record and doesn't change anything else.
  Chats written to in the last 2 minutes may still be open, so the app asks first.
- **Memories**: deleting one also removes its line from the project's `MEMORY.md`. Restoring puts the line back where it was.
  The form changes only the `name`, `description` and `type` header lines. Everything else stays exactly as written.
- **Codex** (`$CODEX_HOME`, default `~/.codex`): deleting saves the chat's rows from Codex's databases, its index line and its rollout file to the trash.
  It does this only for the database versions it knows, and changes nothing if Codex is mid-write.
- **OpenCode** (`~/.local/share/opencode/opencode.db`): deleting copies every row of the chat, including helper sessions, to the trash, so a restore is exact.
- The trash and saved titles live in `~/.local/share/claude-manager/`.

## Build from source

You need Rust and the Tauri 2 Linux packages (WebKitGTK 4.1 and GTK 3 development files).

```sh
./install.sh          # build and install to ~/Applications/agent-chat-manager
cd src-tauri && cargo test
```

The UI is a single file, `ui/index.html`. The Rust side is in `src-tauri/src`: `history.rs` reads, `ops.rs` changes files, and `update.rs` handles updates and the menu entry.

## License

[MIT](LICENSE): do whatever you like with it (use, change, share, even sell it).
Just keep the copyright notice with the author's name in your copy.

## Disclaimer

This is an unofficial community tool. It isn't affiliated with or endorsed by Anthropic.
