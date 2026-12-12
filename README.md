# Claude Code Manager

A small desktop app for Linux to tidy up your [Claude Code](https://claude.com/claude-code) data in `~/.claude/projects`, and your [opencode](https://opencode.ai) sessions too:

- **Conversations**, grouped by where they were started: **Terminal**, **VS Code**, the **Claude app** or **opencode**.
  Read them, rename them, or delete them one at a time or in bulk.
- **Memories**: edit them in a simple form (name, type, description, text), create new ones, or delete them.
  Deleting a memory also removes its line from the project's `MEMORY.md` index.
- **opencode rules**: edit opencode's global `AGENTS.md` (its equivalent of `CLAUDE.md`) from the Memories tab.
- **Trash**: nothing is deleted straight away. Everything goes to a trash you can restore from (and there's an **Undo** right after you delete).

It runs in its own native window (GTK + WebKit). Close the window and it's gone. There's no terminal and no browser tab.

## Install

You need Python 3 plus the GTK WebKit bindings. Most desktops already have them.

| Distro | Packages |
| --- | --- |
| Arch / CachyOS / Manjaro | `python-gobject webkit2gtk-4.1` |
| Fedora | `python3-gobject webkit2gtk4.1` |
| Debian / Ubuntu | `python3-gi gir1.2-webkit2-4.1` |

Then grab `claude-code-manager` from the [latest release](../../releases/latest) (or build it, below), make it executable and open it:

```sh
chmod +x claude-code-manager
./claude-code-manager
```

The first time it runs, it adds **Claude Code Manager** to your app menu with its icon, so after that you can open it from the menu or pin it to your taskbar. If you move the file, it updates the menu entry the next time you open it.

To remove it from the menu: `./claude-code-manager --uninstall`, then delete the file.

## Build from source

```sh
python3 build.py              # -> dist/claude-code-manager
python3 build.py --install    # -> ~/Applications/claude-code-manager
```

`build.py` bundles `src/claude_manager.py` and `src/index.html` into one self-contained file. It uses only the Python standard library.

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
