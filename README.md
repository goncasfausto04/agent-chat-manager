# Agent Chat Manager

## Rust preview branch

This branch pairs the existing UI with a Rust and Tauri 2 backend on Linux.
It reads a snapshot of local chats, Claude memories and OpenCode rules. Edits,
renames, visibility changes and Trash are temporary. Closing the preview or
choosing **Reset preview** drops all changes. The preview does not load the
stable app's Trash or saved aliases, install updates, or modify assistant files.
Storage numbers estimate transcript sizes. Large collections may take longer
to open because the preview keeps displayable messages in memory.

With Rust, Cargo, GTK 3, WebKitGTK 4.1 and SQLite development packages installed,
run these commands from the repository root.

```sh
cargo test --locked --manifest-path src-tauri/Cargo.toml
./src-tauri/install-preview.sh
```

Open **Agent Chat Manager (Rust Preview)** from the desktop menu. Run
`~/Applications/agent-chat-manager-preview --summary` for counts only, or
`--smoke-test` to open a window, render the list, read the first chat if
present and exit. The original **Agent Chat Manager** remains installed separately.

## Stable Python app

A Linux desktop app for browsing local coding assistant history by project or source.

- **Claude Code and OpenCode** support viewing, renaming, bulk deletion and restore.
- **Codex** reads active and archived rollout logs and session titles under `$CODEX_HOME` (default `~/.codex`). Subagent logs are skipped. Delete moves a local Codex rollout and its index and history entries to Trash. Close active chats first. Restore brings the saved data back. Cloud copies are outside the scope of this app.
- **Google Antigravity** looks under `~/.gemini/{antigravity,antigravity-ide,antigravity-cli}` for JSONL transcripts and Markdown documents in brain folders. Binary-only conversations appear as file listings.
- **Rename and Hide** for Codex and Antigravity affect only this manager. Use Hidden to show a chat again. Local preferences live in `~/.local/share/claude-manager/organization.sqlite`.
- **Memories**: edit them in a simple form (name, type, description, text), create new ones, or delete them.
  Deleting a memory also removes its line from the project's `MEMORY.md` index.
- **opencode rules**: edit opencode's global `AGENTS.md` (its equivalent of `CLAUDE.md`) from the Memories tab.
- **Trash**: nothing is deleted straight away. Everything goes to a trash you can restore from (and there's an **Undo** right after you delete).

It runs in its own native window (GTK + WebKit). Close the window and it's gone. There's no terminal and no browser tab.

## Updates

The installed app checks the public GitHub Releases API at launch. No chat data is sent.
Choose **Check for updates** at the top to check again. Confirm the download, then close and reopen the app.
The updater checks the release asset against GitHub's SHA-256 digest and keeps the prior executable beside it with a `.previous` suffix.
Versions before 1.2.0 need a one-time manual installation. Use a writable folder such as `~/Applications`.

## Selecting chats

Click a checkbox or Ctrl-click a row to toggle a chat. Shift-click another checkbox or row to select the range in either direction. A normal row click opens the chat.

- Ctrl+A selects all deletable chats in the current results.
- Escape clears the selection. Delete moves selected chats to Trash after confirmation for multiple chats.
- Press / to search. Use 1 for Conversations, 2 for Memories, 3 for Trash and 4 for Storage.

## Cleanup

Filter by project, assistant, or last activity. **Select all** selects the deletable chats in the filtered list.
Use **Storage** for estimated sizes across assistants. The estimates exclude Trash and database overhead.

## Install

You need Python 3 plus the GTK WebKit bindings. Most desktops already have them.

| Distro | Packages |
| --- | --- |
| Arch / CachyOS / Manjaro | `python-gobject webkit2gtk-4.1` |
| Fedora | `python3-gobject webkit2gtk4.1` |
| Debian / Ubuntu | `python3-gi gir1.2-webkit2-4.1` |

Then grab `agent-chat-manager` from the [latest release](../../releases/latest) (or build it, below), make it executable and open it:

```sh
chmod +x agent-chat-manager
./agent-chat-manager
```

The first time it runs, it adds **Agent Chat Manager** to your app menu with its icon, so after that you can open it from the menu or pin it to your taskbar. If you move the file, it updates the menu entry the next time you open it.

To remove it from the menu: `./agent-chat-manager --uninstall`, then delete the file.

## Build from source

```sh
python3 build.py              # -> dist/agent-chat-manager
python3 build.py --install    # -> ~/Applications/agent-chat-manager
```

`build.py` bundles `src/claude_manager.py` and `ui/index.html` into one self-contained file. It uses only the Python standard library.

During development you can run the source directly:

```sh
python3 src/claude_manager.py             # native window
python3 src/claude_manager.py --browser   # open in your web browser instead
python3 src/claude_manager.py --debug     # native window with the WebKit inspector (right-click → Inspect)
```

## How it works

- A tiny HTTP server runs on `127.0.0.1` on a random port. It accepts only requests carrying a random per-launch token, so other websites can't talk to it.
- **Where a conversation came from** is read from the `entrypoint` field Claude Code writes into each transcript: `cli` means terminal and `claude-vscode` means VS Code. Claude desktop-app sessions are recognised by their workspace living under `~/.config/Claude`.
- **Deleting a conversation** moves its `.jsonl` transcript, its folder (tool outputs, subagent logs) and its `~/.claude/file-history/<id>` snapshots into `~/.local/share/claude-manager/trash`.
  Conversations written to in the last 2 minutes are flagged as probably still open, and the app asks before deleting them.
- **opencode** sessions are read from opencode's SQLite database (`~/.local/share/opencode/opencode.db`).
  Deleting one first copies every row that belongs to it, including subagent child sessions, into the trash, so a restore puts them back exactly.
- **Renaming** a Claude Code conversation appends a `custom-title` record to the transcript. The original content isn't changed.
- **Editing a memory in the form** rewrites only the `name`, `description` and `type` fields. Any other front-matter fields are kept exactly as they were.

## Shortcuts

| Key | Action |
| --- | --- |
| `/` | Search |
| `1` `2` `3` | Conversations / Memories / Trash |
| `Ctrl+S` | Save memory |
| `Esc` | Close dialog / clear selection |

## License

[MIT](LICENSE): do whatever you like with it (use, change, share, even sell it).
Just keep the copyright notice with the author's name in your copy.

## Disclaimer

This is an unofficial community tool. It isn't affiliated with or endorsed by Anthropic.
