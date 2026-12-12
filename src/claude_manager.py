#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
# Copyright (c) 2026 Gonçalo Faustino. MIT License: see LICENSE (keep this notice in copies).
"""Claude Code file manager — browse, rename, delete conversations and edit memories
in ~/.claude/projects. Runs a local web UI on 127.0.0.1 only. Stdlib only.

Deletions go to a trash folder (~/.local/share/claude-manager/trash) and can be restored.
"""
import http.server
import json
import os
import subprocess
import re
import secrets
import shutil
import socketserver
import sqlite3
import base64
import sys
import threading
import time
import webbrowser
from pathlib import Path
from urllib.parse import urlparse, parse_qs

HOME = Path.home()
CLAUDE = HOME / ".claude"
PROJECTS = CLAUDE / "projects"
FILE_HISTORY = CLAUDE / "file-history"
APP_DIR = Path(__file__).resolve().parent
DATA_DIR = HOME / ".local" / "share" / "claude-manager"
TRASH = DATA_DIR / "trash"
APP_ID = "local.ClaudeCodeManager"
TOKEN = secrets.token_urlsafe(24)
ACTIVE_SECONDS = 120          # a session written to this recently may still be open
IDLE_EXIT_SECONDS = 90        # quit when the browser tab has been gone this long
UUID_RE = re.compile(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
MEM_NAME_RE = re.compile(r"^[A-Za-z0-9._-]+\.md$")
XDG_DATA = Path(os.environ.get("XDG_DATA_HOME") or HOME / ".local" / "share")
XDG_CONFIG = Path(os.environ.get("XDG_CONFIG_HOME") or HOME / ".config")
OC_DB = XDG_DATA / "opencode" / "opencode.db"
OC_RULES = XDG_CONFIG / "opencode" / "AGENTS.md"
OC_PREFIX = "opencode:"
OC_ID_RE = re.compile(r"^ses_[A-Za-z0-9]+$")

last_ping = time.time()
_cache = {}  # path -> (mtime, size, info)


# ---------------------------------------------------------------- helpers

def safe_project(name):
    p = (PROJECTS / name).resolve()
    if p.parent != PROJECTS.resolve() or not p.is_dir():
        raise ValueError("bad project")
    return p


def source_of(entrypoints, project_name, bridge):
    eps = set(entrypoints)
    if "claude-vscode" in eps:
        return "vscode"
    if any("desktop" in e for e in eps) or "-config-Claude-" in project_name:
        return "app"
    if "cli" in eps:
        return "terminal"
    if eps:
        return "other:" + ",".join(sorted(eps))
    return "unknown"


def text_of(content):
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "\n".join(b.get("text", "") for b in content
                         if isinstance(b, dict) and b.get("type") == "text")
    return ""


WRAPPER_RE = re.compile(r"<(ide_[a-z_]+|system-reminder)>[\s\S]*?</\1>")


def clean_prompt(t):
    return WRAPPER_RE.sub("", t or "").strip()


def is_noise(t):
    t = clean_prompt(t)
    return (not t or t.startswith("<local-command") or t.startswith("<command-")
            or t.startswith("<task-notification") or t.startswith("<system-reminder")
            or t.startswith("<ide_")
            or t.startswith("This session is being continued"))


def scan_session(path, project_name):
    st = path.stat()
    c = _cache.get(str(path))
    if c and c[0] == st.st_mtime and c[1] == st.st_size:
        return c[2]
    eps, ai_title, custom_title, summary, first_prompt = set(), None, None, None, None
    first_ts = last_ts = None
    n_user = n_asst = 0
    cwd = None
    bridge = False
    with open(path, encoding="utf-8", errors="replace") as f:
        for line in f:
            try:
                d = json.loads(line)
            except Exception:
                continue
            if not isinstance(d, dict):
                continue
            t = d.get("type")
            if d.get("entrypoint"):
                eps.add(d["entrypoint"])
            if d.get("cwd") and not cwd:
                cwd = d["cwd"]
            ts = d.get("timestamp")
            if isinstance(ts, str):
                first_ts = first_ts or ts
                last_ts = ts
            if t == "ai-title" and d.get("aiTitle"):
                ai_title = d["aiTitle"]
            elif t == "custom-title" and d.get("customTitle"):
                custom_title = d["customTitle"]
            elif t == "summary" and d.get("summary"):
                summary = d["summary"]
            elif t == "bridge-session":
                bridge = True
            elif t == "user" and not d.get("isMeta") and not d.get("isSidechain"):
                txt = clean_prompt(text_of((d.get("message") or {}).get("content")))
                if txt and not is_noise(txt):
                    n_user += 1
                    if not first_prompt:
                        first_prompt = txt[:300]
            elif t == "assistant" and not d.get("isSidechain"):
                n_asst += 1
    side = path.with_suffix("")
    size = st.st_size + (dir_size(side) if side.is_dir() else 0)
    info = {
        "id": path.stem,
        "project": project_name,
        "title": custom_title or ai_title or summary or (first_prompt or "(no prompt)")[:80],
        "customTitle": custom_title,
        "firstPrompt": first_prompt or "",
        "source": source_of(eps, project_name, bridge),
        "remote": bridge,
        "cwd": cwd,
        "created": first_ts,
        "updated": last_ts,
        "mtime": st.st_mtime,
        "active": time.time() - st.st_mtime < ACTIVE_SECONDS,
        "userMessages": n_user,
        "assistantMessages": n_asst,
        "size": size,
    }
    _cache[str(path)] = (st.st_mtime, st.st_size, info)
    return info


def dir_size(p):
    total = 0
    for root, _, files in os.walk(p):
        for fn in files:
            try:
                total += os.path.getsize(os.path.join(root, fn))
            except OSError:
                pass
    return total


def project_label(pdir, sessions):
    for s in sessions:
        if s.get("cwd"):
            return s["cwd"]
    name = pdir.name
    if "-config-Claude-" in name:
        return "Claude app scratch workspace"
    return decode_folder(name)


def decode_folder(name):
    """Folder names replace '/', '.', '_' and '-' with '-'; find the real path on disk if it exists."""
    parts = name.lstrip("-").split("-")

    def walk(base, i):
        if i == len(parts):
            return base
        for j in range(len(parts), i, -1):
            chunk = parts[i:j]
            for cand in candidates(chunk):
                p = base / cand
                if p.is_dir():
                    r = walk(p, j)
                    if r:
                        return r
        return None

    def candidates(chunk):
        out = []
        if chunk and chunk[0] == "" and len(chunk) > 1:  # "--config" -> ".config"
            for sep in ("-", "_", "."):
                out.append("." + sep.join(chunk[1:]))
        for sep in ("-", "_", "."):
            out.append(sep.join(chunk))
        return out

    found = walk(Path("/"), 0)
    return str(found) if found else "/" + name.lstrip("-").replace("-", "/")


def list_everything():
    out = []
    for pdir in sorted(PROJECTS.iterdir()):
        if not pdir.is_dir():
            continue
        sessions = []
        for f in pdir.glob("*.jsonl"):
            try:
                sessions.append(scan_session(f, pdir.name))
            except Exception as e:
                sessions.append({"id": f.stem, "project": pdir.name, "title": f"(unreadable: {e})",
                                 "source": "unknown", "size": 0, "mtime": 0})
        mem_dir = pdir / "memory"
        memories = []
        if mem_dir.is_dir():
            for m in sorted(mem_dir.glob("*.md")):
                memories.append({"name": m.name, "size": m.stat().st_size,
                                 "mtime": m.stat().st_mtime, "meta": parse_frontmatter(m)})
        out.append({
            "name": pdir.name,
            "label": project_label(pdir, sessions),
            "sessions": sorted(sessions, key=lambda s: s.get("mtime", 0), reverse=True),
            "memories": memories,
        })
    out.extend(oc_projects())
    return out


def parse_frontmatter(path):
    try:
        txt = path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return {}
    meta = {}
    if txt.startswith("---"):
        end = txt.find("\n---", 3)
        if end > 0:
            for line in txt[3:end].splitlines():
                m = re.match(r"\s*(name|description|type)\s*:\s*(.*)", line)
                if m:
                    meta[m.group(1)] = m.group(2).strip()
    return meta


def read_conversation(project, sid):
    if project.startswith(OC_PREFIX):
        return oc_read_conversation(sid)
    pdir = safe_project(project)
    if not UUID_RE.match(sid):
        raise ValueError("bad id")
    path = pdir / f"{sid}.jsonl"
    msgs = []
    with open(path, encoding="utf-8", errors="replace") as f:
        for line in f:
            try:
                d = json.loads(line)
            except Exception:
                continue
            if not isinstance(d, dict) or d.get("isSidechain"):
                continue
            t = d.get("type")
            if t not in ("user", "assistant"):
                continue
            content = (d.get("message") or {}).get("content")
            ts = d.get("timestamp")
            if t == "user":
                if d.get("isMeta"):
                    continue
                txt = text_of(content)
                if txt.strip():
                    msgs.append({"role": "user", "text": txt, "ts": ts, "noise": is_noise(txt)})
            else:
                if isinstance(content, list):
                    for b in content:
                        if not isinstance(b, dict):
                            continue
                        if b.get("type") == "text" and b.get("text", "").strip():
                            msgs.append({"role": "assistant", "text": b["text"], "ts": ts})
                        elif b.get("type") == "tool_use":
                            inp = b.get("input") or {}
                            hint = (inp.get("description") or inp.get("file_path") or inp.get("command")
                                    or inp.get("pattern") or inp.get("url") or "")
                            msgs.append({"role": "tool", "text": f"{b.get('name')}: {str(hint)[:200]}", "ts": ts})
    return msgs


# ---------------------------------------------------------------- opencode
# opencode keeps everything in one SQLite database. Reads use a read-only connection; deletes first
# copy every row belonging to the session (and its subagent child sessions) into the trash so a
# restore can put them back exactly.

def oc_available():
    return OC_DB.is_file()


def oc_connect(write=False):
    if write:
        c = sqlite3.connect(OC_DB, timeout=10)
    else:
        c = sqlite3.connect(f"file:{OC_DB}?mode=ro", uri=True, timeout=10)
    c.row_factory = sqlite3.Row
    return c


def oc_has(c, table):
    return c.execute("select 1 from sqlite_master where type='table' and name=?", (table,)).fetchone() is not None


def oc_iso(ms):
    if not ms:
        return None
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(ms / 1000)) + ".%03dZ" % (ms % 1000)


def oc_json(text):
    try:
        return json.loads(text)
    except Exception:
        return {}


def oc_projects():
    if not oc_available():
        return []
    try:
        c = oc_connect()
        if not oc_has(c, "session_v2"):
            return []
        stats = {r["session_id"]: r for r in c.execute(
            "select session_id, sum(type='user') users, sum(length(data)) bytes from session_message group by session_id")}
        parts = {r["session_id"]: r["bytes"] for r in c.execute(
            "select session_id, sum(length(data)) bytes from session_part group by session_id")}
        first = {}
        for r in c.execute("select session_id, data from session_message where type='user' order by seq desc"):
            first[r["session_id"]] = r["data"]          # ends up holding the earliest one
        worktrees = {r["id"]: r["worktree"] for r in c.execute("select id, worktree from project")}
        models = {}
        for r in c.execute("select session_id, data from session_message where type='assistant' order by seq"):
            m = oc_json(r["data"]).get("model") or {}
            if isinstance(m, dict) and m.get("id"):
                models[r["session_id"]] = m["id"]          # latest model used wins
        projects = {}
        now = time.time()
        for r in c.execute("select * from session_v2 where parent_id is null order by time_updated desc"):
            sid = r["id"]
            prompt = (oc_json(first.get(sid, "{}")).get("text") or "").strip()
            st = stats.get(sid)
            busy = r["time_busy"] and (not r["time_idle"] or r["time_busy"] > r["time_idle"])
            updated = (r["time_updated"] or 0) / 1000
            pid = OC_PREFIX + r["project_id"]
            label = worktrees.get(r["project_id"]) or r["directory"]
            p = projects.setdefault(pid, {"name": pid, "label": label, "sessions": [], "memories": []})
            p["sessions"].append({
                "id": sid, "project": pid,
                "title": r["title"] or (prompt[:80] or "(untitled)"),
                "customTitle": None,
                "firstPrompt": prompt[:300],
                "source": "opencode",
                "remote": bool(r["share_url"]),
                "cwd": r["directory"],
                "created": oc_iso(r["time_created"]),
                "updated": oc_iso(r["time_updated"]),
                "mtime": updated,
                "active": bool(busy) or now - updated < ACTIVE_SECONDS,
                "userMessages": (st["users"] if st else 0) or 0,
                "assistantMessages": 0,
                "size": ((st["bytes"] if st else 0) or 0) + (parts.get(sid) or 0),
                "model": models.get(sid) or oc_model(r["model"]),
            })
        return list(projects.values())
    except sqlite3.Error as e:
        print("opencode database unreadable:", e)
        return []


def oc_model(v):
    d = oc_json(v) if isinstance(v, str) and v.startswith("{") else v
    if isinstance(d, dict):
        return d.get("id") or d.get("modelID")
    return d or None


def oc_check_id(sid):
    if not OC_ID_RE.match(sid or ""):
        raise ValueError("bad opencode session id")


def oc_read_conversation(sid):
    oc_check_id(sid)
    c = oc_connect()
    parts = {}
    for r in c.execute("select message_id, type, data from session_part where session_id=? order by message_id, ordinal", (sid,)):
        parts.setdefault(r["message_id"], []).append(r)
    msgs = []
    for m in c.execute("select id, type, time_created, data from session_message where session_id=? order by seq", (sid,)):
        ts = oc_iso(m["time_created"])
        d = oc_json(m["data"])
        if m["type"] == "user":
            if (d.get("text") or "").strip():
                msgs.append({"role": "user", "text": d["text"], "ts": ts})
            continue
        if m["type"] != "assistant":
            continue
        for p in parts.get(m["id"], []):
            pd = oc_json(p["data"])
            if p["type"] == "text" and (pd.get("text") or "").strip():
                msgs.append({"role": "assistant", "text": pd["text"], "ts": ts})
            elif p["type"] == "tool":
                inp = (pd.get("state") or {}).get("input") or {}
                hint = (inp.get("description") or inp.get("path") or inp.get("filePath") or inp.get("command")
                        or inp.get("pattern") or inp.get("url") or "")
                msgs.append({"role": "tool", "text": f"{pd.get('name')}: {str(hint)[:200]}", "ts": ts})
        if not parts.get(m["id"]):              # older layout: text inside the message itself
            for b in d.get("content") or []:
                if isinstance(b, dict) and b.get("type") == "text" and (b.get("text") or "").strip():
                    msgs.append({"role": "assistant", "text": b["text"], "ts": ts})
    return msgs


def oc_session_tree(c, sid):
    ids, frontier = [sid], [sid]
    while frontier:
        q = ",".join("?" * len(frontier))
        frontier = [r[0] for r in c.execute(f"select id from session_v2 where parent_id in ({q})", frontier)]
        ids += [i for i in frontier if i not in ids]
    return ids


def oc_session_tables(c):
    """Every table holding per-session rows, children before session_v2 itself."""
    out = []
    for (t,) in c.execute("select name from sqlite_master where type='table' and name not like 'sqlite_%'"):
        cols = [r[1] for r in c.execute(f'pragma table_info("{t}")')]
        if t != "session_v2" and "session_id" in cols:
            out.append(t)
    return out


def oc_encode(v):
    return {"__b64__": base64.b64encode(v).decode()} if isinstance(v, (bytes, bytearray)) else v


def oc_decode(v):
    return base64.b64decode(v["__b64__"]) if isinstance(v, dict) and "__b64__" in v else v


def oc_delete_session(sid, force=False):
    oc_check_id(sid)
    c = oc_connect(write=True)
    row = c.execute("select * from session_v2 where id=?", (sid,)).fetchone()
    if not row:
        raise ValueError("not found")
    busy = row["time_busy"] and (not row["time_idle"] or row["time_busy"] > row["time_idle"])
    if not force and (busy or time.time() - (row["time_updated"] or 0) / 1000 < ACTIVE_SECONDS):
        raise ValueError("ACTIVE")
    try:
        c.execute("begin immediate")
        ids = oc_session_tree(c, sid)
        q = ",".join("?" * len(ids))
        dump = {"session_v2": [dict(r) for r in c.execute(f"select * from session_v2 where id in ({q})", ids)]}
        tables = oc_session_tables(c)
        for t in tables:
            dump[t] = [dict(r) for r in c.execute(f'select * from "{t}" where session_id in ({q})', ids)]
        entry = trash_move([], "conversation", row["title"] or sid,
                           {"project": OC_PREFIX + row["project_id"], "opencode": {"db": str(OC_DB), "sessions": ids}})
        (TRASH / entry / "opencode-rows.json").write_text(json.dumps(
            {t: [{k: oc_encode(v) for k, v in r.items()} for r in rows] for t, rows in dump.items()}))
        for t in tables:
            c.execute(f'delete from "{t}" where session_id in ({q})', ids)
        c.execute(f"delete from session_v2 where id in ({q})", ids)
        c.commit()
        return entry
    except Exception:
        c.rollback()
        raise
    finally:
        c.close()


def oc_restore(entry):
    dump = json.loads((entry / "opencode-rows.json").read_text())
    c = oc_connect(write=True)
    try:
        c.execute("begin immediate")
        order = ["session_v2", "session_message"] + [t for t in dump if t not in ("session_v2", "session_message")]
        for t in order:
            if not dump.get(t) or not oc_has(c, t):
                continue
            cols_now = {r[1] for r in c.execute(f'pragma table_info("{t}")')}
            for r in dump[t]:
                keys = [k for k in r if k in cols_now]
                c.execute(f'insert into "{t}" ({",".join(chr(34) + k + chr(34) for k in keys)}) '
                          f'values ({",".join("?" * len(keys))})', [oc_decode(r[k]) for k in keys])
        c.commit()
    except sqlite3.IntegrityError:
        c.rollback()
        raise ValueError("this opencode session already exists, not overwriting")
    except Exception:
        c.rollback()
        raise
    finally:
        c.close()


def oc_rename_session(sid, title):
    oc_check_id(sid)
    title = title.strip().replace("\n", " ")[:200]
    if not title:
        raise ValueError("empty title")
    c = oc_connect(write=True)
    with c:
        if c.execute("update session_v2 set title=? where id=?", (title, sid)).rowcount != 1:
            raise ValueError("not found")
    c.close()


def oc_rules_info():
    return {"available": oc_available() or OC_RULES.parent.is_dir(), "path": str(OC_RULES),
            "exists": OC_RULES.is_file(),
            "size": OC_RULES.stat().st_size if OC_RULES.is_file() else 0,
            "mtime": OC_RULES.stat().st_mtime if OC_RULES.is_file() else None}


# ---------------------------------------------------------------- trash

def trash_move(items, kind, label, extra=None):
    """items: list of absolute Paths. Moves them to a new trash entry and records origin."""
    entry = TRASH / f"{time.strftime('%Y%m%d-%H%M%S')}-{secrets.token_hex(3)}"
    entry.mkdir(parents=True)
    moved = []
    for i, p in enumerate(items):
        if p.exists():
            dest = entry / f"{i}-{p.name}"
            shutil.move(str(p), str(dest))
            moved.append({"from": str(p), "stored": dest.name})
    meta = {"kind": kind, "label": label, "deleted": time.time(), "items": moved}
    if extra:
        meta.update(extra)
    (entry / "meta.json").write_text(json.dumps(meta, indent=2))
    return entry.name


def trash_list():
    out = []
    if TRASH.is_dir():
        for e in sorted(TRASH.iterdir(), reverse=True):
            try:
                meta = json.loads((e / "meta.json").read_text())
                meta["id"] = e.name
                out.append(meta)
            except Exception:
                pass
    return out


def trash_entry(eid):
    e = (TRASH / eid).resolve()
    if e.parent != TRASH.resolve() or not e.is_dir():
        raise ValueError("bad trash id")
    return e


def trash_restore(eid):
    e = trash_entry(eid)
    meta = json.loads((e / "meta.json").read_text())
    if meta.get("opencode"):
        oc_restore(e)
    for it in meta["items"]:
        dest = Path(it["from"])
        if dest.exists():
            raise ValueError(f"{dest} already exists, not overwriting")
    for it in meta["items"]:
        dest = Path(it["from"])
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.move(str(e / it["stored"]), str(dest))
    if meta.get("indexLine") and meta.get("indexFile"):
        idx = Path(meta["indexFile"])
        cur = idx.read_text(encoding="utf-8") if idx.exists() else ""
        if meta["indexLine"] not in cur:
            idx.write_text(cur.rstrip("\n") + ("\n" if cur.strip() else "") + meta["indexLine"] + "\n",
                           encoding="utf-8")
    shutil.rmtree(e)


def trash_purge(eid=None):
    if eid:
        shutil.rmtree(trash_entry(eid))
    elif TRASH.is_dir():
        shutil.rmtree(TRASH)


# ---------------------------------------------------------------- actions

def delete_session(project, sid, force=False):
    if project.startswith(OC_PREFIX):
        return oc_delete_session(sid, force)
    pdir = safe_project(project)
    if not UUID_RE.match(sid):
        raise ValueError("bad id")
    jsonl = pdir / f"{sid}.jsonl"
    if not jsonl.exists():
        raise ValueError("not found")
    if not force and time.time() - jsonl.stat().st_mtime < ACTIVE_SECONDS:
        raise ValueError("ACTIVE")
    info = scan_session(jsonl, project)
    items = [jsonl, pdir / sid, FILE_HISTORY / sid]
    _cache.pop(str(jsonl), None)
    return trash_move(items, "conversation", info["title"], {"project": project})


def rename_session(project, sid, title):
    if project.startswith(OC_PREFIX):
        return oc_rename_session(sid, title)
    pdir = safe_project(project)
    if not UUID_RE.match(sid):
        raise ValueError("bad id")
    jsonl = pdir / f"{sid}.jsonl"
    if not jsonl.exists():
        raise ValueError("not found")
    title = title.strip().replace("\n", " ")[:200]
    if not title:
        raise ValueError("empty title")
    with open(jsonl, "a", encoding="utf-8") as f:
        f.write(json.dumps({"type": "custom-title", "customTitle": title, "sessionId": sid}) + "\n")


def mem_path(project, name):
    pdir = safe_project(project)
    if not MEM_NAME_RE.match(name):
        raise ValueError("memory file names must look like some-name.md")
    return pdir / "memory" / name


def read_memory(project, name):
    return mem_path(project, name).read_text(encoding="utf-8", errors="replace")


def write_memory(project, name, content, create=False):
    p = mem_path(project, name)
    if create and p.exists():
        raise ValueError("a memory with that file name already exists")
    p.parent.mkdir(exist_ok=True)
    p.write_text(content, encoding="utf-8")


def delete_memory(project, name):
    p = mem_path(project, name)
    if not p.exists():
        raise ValueError("not found")
    extra = {"project": project}
    if name != "MEMORY.md":
        idx = p.parent / "MEMORY.md"
        if idx.exists():
            lines = idx.read_text(encoding="utf-8").splitlines(keepends=True)
            keep, removed = [], None
            for ln in lines:
                if removed is None and f"({name})" in ln:
                    removed = ln.rstrip("\n")
                else:
                    keep.append(ln)
            if removed:
                idx.write_text("".join(keep), encoding="utf-8")
                extra.update(indexLine=removed, indexFile=str(idx))
    return trash_move([p], "memory", f"{name}", extra)


# ---------------------------------------------------------------- server

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def _send(self, code, body, ctype="application/json"):
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(data)

    def _authed(self):
        host = (self.headers.get("Host") or "").split(":")[0]
        return host in ("127.0.0.1", "localhost") and secrets.compare_digest(
            self.headers.get("X-Token", ""), TOKEN)

    def do_GET(self):
        global last_ping
        u = urlparse(self.path)
        q = {k: v[0] for k, v in parse_qs(u.query).items()}
        if u.path == "/":
            if q.get("t") != TOKEN:
                return self._send(403, b"Open the link printed by claude-manager.", "text/plain")
            last_ping = time.time()
            return self._send(200, PAGE.replace("__TOKEN__", TOKEN).encode(), "text/html; charset=utf-8")
        if not self._authed():
            return self._send(403, {"error": "forbidden"})
        last_ping = time.time()
        try:
            if u.path == "/api/all":
                return self._send(200, {"projects": list_everything(), "trash": trash_list(),
                                        "opencode": {"available": oc_available(), "rules": oc_rules_info()}})
            if u.path == "/api/oc-rules":
                return self._send(200, {"content": OC_RULES.read_text(encoding="utf-8") if OC_RULES.is_file() else ""})
            if u.path == "/api/conversation":
                return self._send(200, {"messages": read_conversation(q["project"], q["id"])})
            if u.path == "/api/memory":
                return self._send(200, {"content": read_memory(q["project"], q["name"])})
            if u.path == "/api/ping":
                return self._send(200, {"ok": True})
        except Exception as e:
            return self._send(400, {"error": str(e)})
        self._send(404, {"error": "not found"})

    def do_POST(self):
        global last_ping
        if not self._authed():
            return self._send(403, {"error": "forbidden"})
        last_ping = time.time()
        n = int(self.headers.get("Content-Length") or 0)
        try:
            b = json.loads(self.rfile.read(n) or b"{}")
            p = urlparse(self.path).path
            if p == "/api/delete-sessions":
                done, active, trash_ids = [], [], []
                for it in b["items"]:
                    try:
                        trash_ids.append(delete_session(it["project"], it["id"], b.get("force", False)))
                        done.append(it["id"])
                    except ValueError as e:
                        if str(e) == "ACTIVE":
                            active.append(it["id"])
                        else:
                            raise
                return self._send(200, {"deleted": done, "active": active, "trash": trash_ids})
            if p == "/api/rename-session":
                rename_session(b["project"], b["id"], b["title"])
            elif p == "/api/save-memory":
                write_memory(b["project"], b["name"], b["content"], b.get("create", False))
            elif p == "/api/save-oc-rules":
                OC_RULES.parent.mkdir(parents=True, exist_ok=True)
                OC_RULES.write_text(b["content"], encoding="utf-8")
            elif p == "/api/delete-oc-rules":
                if not OC_RULES.is_file():
                    raise ValueError("not found")
                return self._send(200, {"trash": [trash_move([OC_RULES], "memory", "opencode AGENTS.md", {"project": "opencode-global"})]})
            elif p == "/api/delete-memory":
                return self._send(200, {"trash": [delete_memory(b["project"], b["name"])]})
            elif p == "/api/trash/restore":
                trash_restore(b["id"])
            elif p == "/api/trash/purge":
                trash_purge(b.get("id"))
            elif p == "/api/quit":
                self._send(200, {"ok": True})
                threading.Thread(target=lambda: (time.sleep(0.3), os._exit(0))).start()
                return
            else:
                return self._send(404, {"error": "not found"})
            return self._send(200, {"ok": True})
        except Exception as e:
            return self._send(400, {"error": str(e)})


def watchdog():
    while True:
        time.sleep(10)
        if time.time() - last_ping > IDLE_EXIT_SECONDS:
            print("Browser tab closed — exiting.")
            os._exit(0)


def start_server():
    class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
        daemon_threads = True

    srv = Server(("127.0.0.1", 0), Handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return f"http://127.0.0.1:{srv.server_address[1]}/?t={TOKEN}"


# ---------------------------------------------------------------- desktop integration

ICON_SVG = """<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128">
  <rect x="6" y="6" width="116" height="116" rx="28" fill="#c4623d"/>
  <path d="M30 42a10 10 0 0 1 10-10h48a10 10 0 0 1 10 10v30a10 10 0 0 1-10 10H58l-16 14V82h-2a10 10 0 0 1-10-10z" fill="#fff"/>
  <g stroke="#c4623d" stroke-width="6" stroke-linecap="round"><path d="M44 48h40M44 64h26"/></g>
</svg>
"""


def self_path():
    return Path(sys.argv[0]).resolve()


def ensure_installed(force=False):
    """Add this program to the app menu (pointing at wherever this file lives) and install its icon."""
    apps = HOME / ".local" / "share" / "applications"
    icon = HOME / ".local" / "share" / "icons" / "hicolor" / "scalable" / "apps" / f"{APP_ID}.svg"
    desktop = apps / f"{APP_ID}.desktop"
    exe = str(self_path()).replace("\\", "\\\\").replace('"', '\\"')
    entry = (
        "[Desktop Entry]\nType=Application\nName=Claude Code Manager\n"
        "GenericName=Conversation & memory manager\n"
        "Comment=Browse, rename and delete Claude Code conversations and memories\n"
        f'Exec="{exe}"\nIcon={APP_ID}\nTerminal=false\nStartupNotify=true\n'
        f"StartupWMClass={APP_ID}\nCategories=Utility;Development;\nKeywords=claude;memory;conversations;\n"
    )
    changed = False
    if force or not icon.exists() or icon.read_text() != ICON_SVG:
        icon.parent.mkdir(parents=True, exist_ok=True)
        icon.write_text(ICON_SVG)
        changed = True
    if force or not desktop.exists() or desktop.read_text() != entry:
        apps.mkdir(parents=True, exist_ok=True)
        desktop.write_text(entry)
        changed = True
    if changed:
        try:   # GNOME Shell only rescans an icon theme when its folder's mtime changes
            os.utime(icon.parents[2])
        except OSError:
            pass
        for cmd in (["update-desktop-database", str(apps)], ["kbuildsycoca6"], ["gtk-update-icon-cache", "-q", str(icon.parents[2])]):
            try:
                import subprocess
                subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=20)
            except Exception:
                pass


def uninstall():
    for p in (HOME / ".local/share/applications" / f"{APP_ID}.desktop",
              HOME / ".local/share/icons/hicolor/scalable/apps" / f"{APP_ID}.svg"):
        p.unlink(missing_ok=True)
    print("Removed the menu entry and icon. Delete this file to finish; your trash is in", TRASH)


def prefers_dark():
    try:   # freedesktop portal: GNOME, KDE and others report the dark/light choice here
        out = subprocess.run(["gdbus", "call", "--session", "-d", "org.freedesktop.portal.Desktop",
                              "-o", "/org/freedesktop/portal/desktop", "-m", "org.freedesktop.portal.Settings.Read",
                              "org.freedesktop.appearance", "color-scheme"],
                             capture_output=True, text=True, timeout=3).stdout
        m = re.search(r"uint32 (\d)", out)
        if m and m.group(1) != "0":
            return m.group(1) == "1"
    except Exception:
        pass
    try:
        out = subprocess.run(["gsettings", "get", "org.gnome.desktop.interface", "color-scheme"],
                             capture_output=True, text=True, timeout=3).stdout
        if "dark" in out:
            return True
    except Exception:
        pass
    try:
        kg = (HOME / ".config" / "kdeglobals").read_text(errors="replace")
        m = re.search(r"^ColorScheme=(.*)$", kg, re.M)
        if m:
            return "dark" in m.group(1).lower()
    except OSError:
        pass
    return "dark" in os.environ.get("GTK_THEME", "").lower()


# ---------------------------------------------------------------- native window

SETTINGS = HOME / ".config" / "claude-code-manager.json"


def run_window():
    import gi
    gi.require_version("Gtk", "3.0")
    gi.require_version("WebKit2", "4.1")
    from gi.repository import Gtk, Gdk, GLib, Gio, WebKit2

    GLib.set_prgname(APP_ID)
    GLib.set_application_name("Claude Code Manager")
    app = Gtk.Application(application_id=APP_ID, flags=Gio.ApplicationFlags.DEFAULT_FLAGS
                          if hasattr(Gio.ApplicationFlags, "DEFAULT_FLAGS") else Gio.ApplicationFlags.FLAGS_NONE)
    state = {"win": None}

    def on_activate(app):
        if state["win"]:                    # launched again: bring the open window forward
            state["win"].present()
            return
        if prefers_dark():
            Gtk.Settings.get_default().set_property("gtk-application-prefer-dark-theme", True)
        try:
            cfg = json.loads(SETTINGS.read_text())
        except Exception:
            cfg = {}
        win = Gtk.ApplicationWindow(application=app, title="Claude Code Manager")
        win.set_icon_name(APP_ID)
        win.set_default_size(cfg.get("w", 1280), cfg.get("h", 840))
        if cfg.get("max"):
            win.maximize()

        view = WebKit2.WebView()
        st = view.get_settings()
        st.set_enable_developer_extras("--debug" in sys.argv)
        st.set_javascript_can_open_windows_automatically(False)
        view.connect("context-menu", lambda *a: "--debug" not in sys.argv)  # no "Reload/Back" menu
        bg = Gdk.RGBA()
        bg.parse("#1b1a17" if prefers_dark() else "#f6f5f1")
        view.set_background_color(bg)

        url = start_server() + "&app=1"

        def on_decide(v, decision, kind):     # keep navigation inside the app
            if kind == WebKit2.PolicyDecisionType.NAVIGATION_ACTION:
                uri = decision.get_navigation_action().get_request().get_uri()
                if not uri.startswith(url.split("/?")[0]):
                    decision.ignore()
                    Gio.AppInfo.launch_default_for_uri(uri, None)
                    return True
            return False
        view.connect("decide-policy", on_decide)
        view.load_uri(url)
        win.add(view)

        def on_delete(*_):
            try:
                SETTINGS.write_text(json.dumps({"w": win.get_size()[0], "h": win.get_size()[1], "max": win.is_maximized()}))
            except Exception:
                pass
            return False
        win.connect("delete-event", on_delete)
        win.show_all()
        state["win"] = win

    app.connect("activate", on_activate)
    app.run([sys.argv[0]])
    os._exit(0)


def run_browser():
    global last_ping
    url = start_server()
    print(f"Claude manager running at {url}\nCtrl+C (or the Quit button) to stop.")
    threading.Thread(target=watchdog, daemon=True).start()
    if "--no-browser" not in sys.argv:
        webbrowser.open(url)
    try:
        while True:
            time.sleep(3600)
    except KeyboardInterrupt:
        pass


def main():
    if "--uninstall" in sys.argv:
        return uninstall()
    if not PROJECTS.is_dir():
        PROJECTS.mkdir(parents=True, exist_ok=True)
    if "--browser" in sys.argv or "--no-browser" in sys.argv:
        return run_browser()
    ensure_installed()
    try:
        run_window()
    except (ImportError, ValueError) as e:
        print("Native window unavailable (", e, ") - falling back to the browser.")
        run_browser()


EMBEDDED_PAGE = None  # filled in by build.py for the single-file app
PAGE = EMBEDDED_PAGE or (APP_DIR / "index.html").read_text(encoding="utf-8")

if __name__ == "__main__":
    main()
