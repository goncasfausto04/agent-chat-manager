//! Everything that changes files. Deletes always go to the manager's trash first, in the same
//! format the earlier Python app used, so items deleted by either version can be restored.
use crate::history::{is_uuid, lines, now, now_f, sha_hex, string, Paths, ACTIVE_SECONDS};
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use rusqlite::{
    params_from_iter,
    types::{Value as Sql, ValueRef},
    Connection, ErrorCode, OpenFlags,
};
use serde_json::{json, Map, Value as V};
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

pub const ACTIVE: &str = "ACTIVE";

// ------------------------------------------------------------------ small helpers

fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}
fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let s = now();
    let (y, m, d) = civil((s / 86_400) as i64);
    let r = s % 86_400;
    let salt = format!("{}-{}-{}", now_f(), std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed));
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}-{}", r / 3600, r % 3600 / 60, r % 60, &sha_hex(salt.as_bytes())[..8])
}
fn exists(p: &Path) -> bool {
    p.symlink_metadata().is_ok()
}
fn copy_all(from: &Path, to: &Path) -> Result<()> {
    let meta = from.symlink_metadata()?;
    if meta.is_dir() {
        fs::create_dir_all(to)?;
        for e in fs::read_dir(from)? {
            let e = e?;
            copy_all(&e.path(), &to.join(e.file_name()))?;
        }
    } else if meta.file_type().is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(from)?, to)?;
    } else {
        fs::copy(from, to)?;
    }
    Ok(())
}
/// Rename, falling back to copy + delete across file systems.
fn move_path(from: &Path, to: &Path) -> Result<()> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(18) => {
            copy_all(from, to)?;
            if from.is_dir() { fs::remove_dir_all(from)? } else { fs::remove_file(from)? }
            Ok(())
        }
        Err(e) => Err(e).with_context(|| format!("Moving {}", from.display())),
    }
}
/// Write a file so it is either fully old or fully new, never half written.
fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_file_name(format!(".{}.{}.tmp", path.file_name().unwrap().to_string_lossy(), std::process::id()));
    let mut f = fs::File::create(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    if let Ok(m) = path.metadata() {
        let _ = fs::set_permissions(&tmp, m.permissions());
    }
    fs::rename(&tmp, path)?;
    Ok(())
}
fn check_title(title: &str) -> Result<String> {
    let t: String = title.trim().replace('\n', " ").chars().take(200).collect();
    ensure!(!t.is_empty(), "The title can't be empty");
    Ok(t)
}

// ------------------------------------------------------------------ trash

pub fn trash_move(p: &Paths, items: &[PathBuf], kind: &str, label: &str, extra: V) -> Result<String> {
    let id = new_id();
    let entry = p.trash().join(&id);
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&entry)?;
    let mut moved = vec![];
    let mut result = Ok(());
    for (i, item) in items.iter().enumerate() {
        if !exists(item) {
            continue;
        }
        let stored = format!("{i}-{}", item.file_name().unwrap_or_default().to_string_lossy());
        if let Err(e) = move_path(item, &entry.join(&stored)) {
            result = Err(e);
            break;
        }
        moved.push(json!({"from":item,"stored":stored}));
    }
    let mut meta = json!({"kind":kind,"label":label,"deleted":now_f(),"items":moved});
    if let V::Object(m) = extra {
        for (k, v) in m {
            meta[k] = v;
        }
    }
    fs::write(entry.join("meta.json"), serde_json::to_vec_pretty(&meta)?)?;
    result.map(|_| id)
}

pub fn trash_list(p: &Paths) -> Vec<V> {
    let mut out: Vec<V> = fs::read_dir(p.trash())
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let e = e.ok()?;
            let mut meta: V = serde_json::from_slice(&fs::read(e.path().join("meta.json")).ok()?).ok()?;
            meta["id"] = json!(e.file_name().to_string_lossy());
            Some(meta)
        })
        .collect();
    out.sort_by(|a, b| b["deleted"].as_f64().unwrap_or(0.0).total_cmp(&a["deleted"].as_f64().unwrap_or(0.0)));
    out
}

fn trash_entry(p: &Paths, id: &str) -> Result<PathBuf> {
    ensure!(!id.is_empty() && !id.contains('/') && id != "." && id != "..", "Unknown trash item");
    let e = p.trash().join(id);
    ensure!(e.is_dir() && !e.is_symlink(), "Unknown trash item");
    Ok(e)
}

pub fn trash_restore(p: &Paths, id: &str) -> Result<()> {
    let e = trash_entry(p, id)?;
    let meta: V = serde_json::from_slice(&fs::read(e.join("meta.json"))?)?;
    if meta["codex"].is_string() {
        return codex_restore(p, &e, &meta);
    }
    if meta["opencode"].is_object() {
        oc_restore(p, &e)?;
    }
    let items = meta["items"].as_array().cloned().unwrap_or_default();
    for it in &items {
        let dest = PathBuf::from(string(&it["from"]));
        ensure!(!exists(&dest), "{} already exists, so it wasn't overwritten", dest.display());
    }
    for it in &items {
        let dest = PathBuf::from(string(&it["from"]));
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        move_path(&e.join(string(&it["stored"])), &dest)?;
    }
    if let (Some(line), Some(file)) = (meta["indexLine"].as_str(), meta["indexFile"].as_str()) {
        let idx = Path::new(file);
        let cur = fs::read_to_string(idx).unwrap_or_default();
        if !cur.contains(line) {
            let mut lines: Vec<String> = cur.lines().map(String::from).collect();
            while lines.last().is_some_and(|l| l.trim().is_empty()) {
                lines.pop();
            }
            let pos = meta["indexPos"].as_u64().map_or(lines.len(), |p| (p as usize).min(lines.len()));
            lines.insert(pos, line.to_string());
            write_atomic(idx, (lines.join("\n") + "\n").as_bytes())?;
        }
    }
    fs::remove_dir_all(&e)?;
    Ok(())
}

pub fn trash_purge(p: &Paths, id: Option<&str>) -> Result<()> {
    match id {
        Some(id) => fs::remove_dir_all(trash_entry(p, id)?)?,
        None if p.trash().is_dir() => fs::remove_dir_all(p.trash())?,
        None => (),
    }
    Ok(())
}

// ------------------------------------------------------------------ Claude Code

fn safe_project(p: &Paths, name: &str) -> Result<PathBuf> {
    ensure!(!name.is_empty() && !name.contains('/') && name != "." && name != "..", "Unknown project");
    let dir = p.projects.join(name);
    ensure!(dir.is_dir() && !dir.is_symlink(), "Unknown project");
    Ok(dir)
}
fn claude_chat(p: &Paths, project: &str, sid: &str) -> Result<(PathBuf, PathBuf)> {
    let dir = safe_project(p, project)?;
    ensure!(is_uuid(sid), "Unknown chat");
    let file = dir.join(format!("{sid}.jsonl"));
    ensure!(file.is_file(), "This chat no longer exists");
    Ok((dir, file))
}

pub fn claude_delete(p: &Paths, project: &str, sid: &str, force: bool, title: &str) -> Result<String> {
    let (dir, file) = claude_chat(p, project, sid)?;
    if !force && now().saturating_sub(crate::history::modified(&file)) < ACTIVE_SECONDS {
        bail!(ACTIVE);
    }
    let items = [file, dir.join(sid), p.file_history.join(sid)];
    trash_move(p, &items, "conversation", title, json!({"project":project}))
}

pub fn claude_rename(p: &Paths, project: &str, sid: &str, title: &str) -> Result<()> {
    let (_, file) = claude_chat(p, project, sid)?;
    let title = check_title(title)?;
    let ends_clean = fs::read(&file)?.last().is_none_or(|b| *b == b'\n');
    let mut f = fs::OpenOptions::new().append(true).open(&file)?;
    let line = json!({"type":"custom-title","customTitle":title,"sessionId":sid});
    writeln!(f, "{}{line}", if ends_clean { "" } else { "\n" })?;
    Ok(())
}

// ------------------------------------------------------------------ memories

fn mem_path(p: &Paths, project: &str, name: &str) -> Result<PathBuf> {
    let dir = safe_project(p, project)?;
    let ok = name.len() > 3
        && name.ends_with(".md")
        && !name.starts_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    ensure!(ok, "Memory file names must look like some-name.md");
    Ok(dir.join("memory").join(name))
}

pub fn memory_read(p: &Paths, project: &str, name: &str) -> Result<String> {
    Ok(String::from_utf8_lossy(&fs::read(mem_path(p, project, name)?)?).into_owned())
}

pub fn memory_write(p: &Paths, project: &str, name: &str, content: &str, create: bool) -> Result<()> {
    let path = mem_path(p, project, name)?;
    ensure!(!(create && exists(&path)), "A memory with that file name already exists");
    fs::create_dir_all(path.parent().unwrap())?;
    write_atomic(&path, content.as_bytes())
}

pub fn memory_delete(p: &Paths, project: &str, name: &str) -> Result<String> {
    let path = mem_path(p, project, name)?;
    ensure!(path.is_file(), "This memory no longer exists");
    let mut extra = json!({"project":project});
    if name != "MEMORY.md" {
        let idx = path.with_file_name("MEMORY.md");
        if let Ok(text) = fs::read_to_string(&idx) {
            let needle = format!("({name})");
            let mut lines: Vec<&str> = text.split_inclusive('\n').collect();
            if let Some(pos) = lines.iter().position(|l| l.contains(&needle)) {
                let line = lines.remove(pos).trim_end_matches('\n').to_string();
                write_atomic(&idx, lines.concat().as_bytes())?;
                // Remember where the line was, so a restore puts it back in the same place.
                extra["indexLine"] = json!(line);
                extra["indexFile"] = json!(idx);
                extra["indexPos"] = json!(pos);
            }
        }
    }
    trash_move(p, &[path], "memory", name, extra)
}

// ------------------------------------------------------------------ OpenCode rules

pub fn rules_info(p: &Paths) -> V {
    let m = p.oc_rules.metadata().ok().filter(|m| m.is_file());
    json!({"available": p.oc_db.is_file() || p.oc_rules.parent().is_some_and(Path::is_dir),
           "path": p.oc_rules, "exists": m.is_some(), "size": m.as_ref().map_or(0, |m| m.len()),
           "mtime": m.map(|_| crate::history::modified(&p.oc_rules))})
}
pub fn rules_read(p: &Paths) -> String {
    fs::read_to_string(&p.oc_rules).unwrap_or_default()
}
pub fn rules_write(p: &Paths, content: &str) -> Result<()> {
    fs::create_dir_all(p.oc_rules.parent().unwrap())?;
    write_atomic(&p.oc_rules, content.as_bytes())
}
pub fn rules_delete(p: &Paths) -> Result<String> {
    ensure!(p.oc_rules.is_file(), "There are no OpenCode rules to delete");
    trash_move(p, std::slice::from_ref(&p.oc_rules), "memory", "opencode AGENTS.md", json!({"project":"opencode-global"}))
}

// ------------------------------------------------------------------ local titles (Codex, Antigravity)

pub fn organize(p: &Paths, project: &str, title: Option<&str>, hidden: Option<bool>) -> Result<()> {
    fs::create_dir_all(&p.data)?;
    let db = Connection::open(p.prefs())?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS prefs (project TEXT PRIMARY KEY, title TEXT, hidden INTEGER DEFAULT 0)")?;
    db.execute("INSERT OR IGNORE INTO prefs(project) VALUES (?)", [project])?;
    if let Some(t) = title {
        db.execute("UPDATE prefs SET title=? WHERE project=?", (check_title(t)?, project))?;
    }
    if let Some(h) = hidden {
        db.execute("UPDATE prefs SET hidden=? WHERE project=?", (h, project))?;
    }
    Ok(())
}

// ------------------------------------------------------------------ SQLite rows <-> JSON (same encoding as before)

fn to_json(v: ValueRef) -> V {
    match v {
        ValueRef::Null => V::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
        ValueRef::Blob(b) => json!({"__b64__": B64.encode(b)}),
    }
}
fn to_sql(v: &V) -> Result<Sql> {
    Ok(match v {
        V::Null => Sql::Null,
        V::Bool(b) => Sql::Integer(i64::from(*b)),
        V::Number(n) => n.as_i64().map(Sql::Integer).unwrap_or_else(|| Sql::Real(n.as_f64().unwrap_or(0.0))),
        V::String(s) => Sql::Text(s.clone()),
        V::Object(o) if o.contains_key("__b64__") => Sql::Blob(B64.decode(string(&o["__b64__"]))?),
        other => Sql::Text(other.to_string()),
    })
}
fn select(c: &Connection, sql: &str, params: &[String]) -> Result<Vec<V>> {
    let mut q = c.prepare(sql)?;
    let names: Vec<String> = q.column_names().map(String::from).collect();
    let mut rows = q.query(params_from_iter(params))?;
    let mut out = vec![];
    while let Some(r) = rows.next()? {
        let mut m = Map::new();
        for (i, n) in names.iter().enumerate() {
            m.insert(n.clone(), to_json(r.get_ref(i)?));
        }
        out.push(V::Object(m));
    }
    Ok(out)
}
fn has_table(c: &Connection, schema: &str, table: &str) -> Result<bool> {
    Ok(c.query_row(&format!("SELECT count(*) FROM {schema}.sqlite_master WHERE type='table' AND name=?"), [table], |r| r.get::<_, i64>(0))? > 0)
}
fn columns(c: &Connection, schema: &str, table: &str) -> Result<Vec<String>> {
    let mut q = c.prepare(&format!("PRAGMA {schema}.table_info(\"{table}\")"))?;
    let cols = q.query_map([], |r| r.get::<_, String>(1))?.collect::<rusqlite::Result<_>>()?;
    Ok(cols)
}
fn insert(c: &Connection, table: &str, row: &Map<String, V>, keys: &[&String]) -> Result<()> {
    let names = keys.iter().map(|k| format!("\"{k}\"")).collect::<Vec<_>>().join(",");
    let marks = vec!["?"; keys.len()].join(",");
    let values = keys.iter().map(|k| to_sql(&row[*k])).collect::<Result<Vec<_>>>()?;
    c.execute(&format!("INSERT INTO {table} ({names}) VALUES ({marks})"), params_from_iter(values))?;
    Ok(())
}
fn is_constraint(e: &anyhow::Error) -> bool {
    matches!(e.downcast_ref::<rusqlite::Error>(), Some(rusqlite::Error::SqliteFailure(f, _)) if f.code == ErrorCode::ConstraintViolation)
}
fn marks(n: usize) -> String {
    vec!["?"; n].join(",")
}

// ------------------------------------------------------------------ OpenCode chats (one SQLite database)

fn oc_open(p: &Paths) -> Result<Connection> {
    let c = Connection::open_with_flags(&p.oc_db, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    c.busy_timeout(Duration::from_secs(10))?;
    Ok(c)
}
fn oc_check(sid: &str) -> Result<()> {
    let ok = sid.len() > 4 && sid.starts_with("ses_") && sid[4..].bytes().all(|b| b.is_ascii_alphanumeric());
    ensure!(ok, "Unknown OpenCode chat");
    Ok(())
}

pub fn oc_delete(p: &Paths, sid: &str, force: bool) -> Result<String> {
    oc_check(sid)?;
    let c = oc_open(p)?;
    c.execute_batch("BEGIN IMMEDIATE")?;
    let mut entry = None;
    let result = (|| -> Result<String> {
        let row = select(&c, "SELECT * FROM session_v2 WHERE id=?", &[sid.into()])?
            .pop()
            .ok_or_else(|| anyhow!("This chat no longer exists"))?;
        let (busy, idle) = (row["time_busy"].as_i64(), row["time_idle"].as_i64());
        let busy = busy.is_some_and(|b| idle.is_none_or(|i| b > i));
        let updated = row["time_updated"].as_i64().unwrap_or(0).max(0) as u64 / 1000;
        if !force && (busy || now().saturating_sub(updated) < ACTIVE_SECONDS) {
            bail!(ACTIVE);
        }
        // The chat plus any helper chats it started.
        let mut ids = vec![sid.to_string()];
        let mut frontier = ids.clone();
        while !frontier.is_empty() {
            let found = select(&c, &format!("SELECT id FROM session_v2 WHERE parent_id IN ({})", marks(frontier.len())), &frontier)?;
            frontier = found.iter().map(|r| string(&r["id"]).to_string()).filter(|i| !ids.contains(i)).collect();
            ids.extend(frontier.iter().cloned());
        }
        let q = marks(ids.len());
        let mut dump = Map::new();
        dump.insert("session_v2".into(), json!(select(&c, &format!("SELECT * FROM session_v2 WHERE id IN ({q})"), &ids)?));
        let tables: Vec<String> = select(&c, "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'", &[])?
            .iter()
            .map(|r| string(&r["name"]).to_string())
            .collect();
        let mut owned = vec![];
        for t in tables {
            if t != "session_v2" && columns(&c, "main", &t)?.iter().any(|c| c == "session_id") {
                dump.insert(t.clone(), json!(select(&c, &format!("SELECT * FROM \"{t}\" WHERE session_id IN ({q})"), &ids)?));
                owned.push(t);
            }
        }
        let title = row["title"].as_str().filter(|t| !t.is_empty()).unwrap_or(sid);
        let project = format!("opencode:{}", string(&row["project_id"]));
        let id = trash_move(p, &[], "conversation", title, json!({"project":project,"opencode":{"db":p.oc_db,"sessions":ids}}))?;
        entry = Some(p.trash().join(&id));
        fs::write(p.trash().join(&id).join("opencode-rows.json"), serde_json::to_vec(&dump)?)?;
        for t in &owned {
            c.execute(&format!("DELETE FROM \"{t}\" WHERE session_id IN ({q})"), params_from_iter(&ids))?;
        }
        c.execute(&format!("DELETE FROM session_v2 WHERE id IN ({q})"), params_from_iter(&ids))?;
        Ok(id)
    })();
    match result {
        Ok(id) => {
            c.execute_batch("COMMIT")?;
            Ok(id)
        }
        Err(e) => {
            let _ = c.execute_batch("ROLLBACK");
            if let Some(e) = entry {
                let _ = fs::remove_dir_all(e);
            }
            Err(e)
        }
    }
}

fn oc_restore(p: &Paths, entry: &Path) -> Result<()> {
    let dump: Map<String, V> = serde_json::from_slice(&fs::read(entry.join("opencode-rows.json"))?)?;
    let c = oc_open(p)?;
    c.execute_batch("BEGIN IMMEDIATE")?;
    let result = (|| -> Result<()> {
        let mut order = vec!["session_v2".to_string(), "session_message".to_string()];
        order.extend(dump.keys().filter(|k| !order.contains(k)).cloned().collect::<Vec<_>>());
        for t in order {
            let Some(rows) = dump.get(&t).and_then(V::as_array) else { continue };
            if rows.is_empty() || !has_table(&c, "main", &t)? {
                continue;
            }
            let now_cols = columns(&c, "main", &t)?;
            for r in rows {
                let r = r.as_object().ok_or_else(|| anyhow!("Damaged backup"))?;
                let keys: Vec<&String> = r.keys().filter(|k| now_cols.contains(k)).collect();
                insert(&c, &format!("\"{t}\""), r, &keys)?;
            }
        }
        Ok(())
    })();
    match result {
        Ok(()) => Ok(c.execute_batch("COMMIT")?),
        Err(e) => {
            let _ = c.execute_batch("ROLLBACK");
            if is_constraint(&e) {
                bail!("This OpenCode chat already exists, so it wasn't overwritten");
            }
            Err(e)
        }
    }
}

pub fn oc_rename(p: &Paths, sid: &str, title: &str) -> Result<()> {
    oc_check(sid)?;
    let title = check_title(title)?;
    let n = oc_open(p)?.execute("UPDATE session_v2 SET title=? WHERE id=?", (title, sid))?;
    ensure!(n == 1, "This chat no longer exists");
    Ok(())
}

// ------------------------------------------------------------------ Codex (rollout file + index + two databases)

const CODEX_TABLES: &[(&str, &str)] = &[
    ("threads", "id=?"),
    ("thread_dynamic_tools", "thread_id=?"),
    ("thread_attachments", "thread_id=?"),
    ("guardian_review_feedback", "thread_id=?"),
    ("thread_read_receipts", "thread_id=?"),
    ("thread_spawn_edges", "parent_thread_id=? OR child_thread_id=?"),
    ("history.thread_turns", "thread_id=?"),
    ("history.thread_items", "thread_id=?"),
    ("history.thread_history_projection_state", "thread_id=?"),
    ("history.thread_realtime_items", "thread_id=?"),
];

fn matching(dir: &Path, prefix: &str, suffix: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.file_name().map(|n| n.to_string_lossy()).is_some_and(|n| n.starts_with(prefix) && n.ends_with(suffix)))
        .collect();
    v.sort();
    v
}

struct Codex {
    db: Connection,
    states: bool,
    histories: bool,
    index: PathBuf,
    _lock: fs::File,
}

fn codex_open(p: &Paths, sid: &str, path: &Path) -> Result<Codex> {
    ensure!(is_uuid(sid), "Invalid Codex chat");
    let name_ok = path.file_name().map(|n| n.to_string_lossy().to_string()).is_some_and(|n| n.ends_with(&format!("{sid}.jsonl")));
    let inside = path.components().all(|c| !matches!(c, Component::ParentDir))
        && ["sessions", "archived_sessions"].iter().any(|r| path.starts_with(p.codex.join(r)));
    ensure!(name_ok && inside && !path.is_symlink(), "Invalid Codex location");
    let states = matching(&p.codex, "state_", ".sqlite");
    let state = p.codex.join("state_5.sqlite");
    ensure!(states.is_empty() || states == [state.clone()], "Unsupported Codex version. No changes made.");
    let history = p.codex.join("thread_history_1.sqlite");
    let histories = matching(&p.codex, "thread_history_", ".sqlite");
    ensure!(histories.is_empty() || histories == [history.clone()], "Unsupported Codex history version. No changes made.");
    let lock = fs::OpenOptions::new().create(true).append(true).open(p.codex.join("session_index.jsonl.lock"))?;
    lock.try_lock().map_err(|_| anyhow!("Codex is busy right now. Try again in a moment."))?;
    let db = if states.is_empty() {
        Connection::open_in_memory()?
    } else {
        Connection::open_with_flags(&state, OpenFlags::SQLITE_OPEN_READ_WRITE)?
    };
    db.busy_timeout(Duration::from_secs(10))?;
    if !histories.is_empty() {
        db.execute("ATTACH DATABASE ? AS history", [history.to_string_lossy()])?;
    }
    db.execute_batch("PRAGMA foreign_keys=ON")?;
    Ok(Codex { db, states: !states.is_empty(), histories: !histories.is_empty(), index: p.codex.join("session_index.jsonl"), _lock: lock })
}

fn split_index(original: &[u8], sid: &str) -> (Vec<u8>, Vec<u8>) {
    let (mut kept, mut matches) = (vec![], vec![]);
    for line in original.split_inclusive(|b| *b == b'\n') {
        let v: V = serde_json::from_slice(line).unwrap_or_default();
        if v["id"] == sid { matches.extend_from_slice(line) } else { kept.extend_from_slice(line) }
    }
    (kept, matches)
}

/// Move the rollout, rewrite the index and commit, undoing every step if any one fails.
fn codex_commit(cx: &Codex, original: &[u8], updated: &[u8], src: &Path, dst: &Path) -> Result<()> {
    let (mut moved, mut changed) = (false, false);
    let result = (|| -> Result<()> {
        ensure!(fs::read(&cx.index).unwrap_or_default() == original, "Codex updated its list. Try again.");
        move_path(src, dst)?;
        moved = true;
        if updated != original {
            write_atomic(&cx.index, updated)?;
            changed = true;
        }
        cx.db.execute_batch("COMMIT")?;
        Ok(())
    })();
    if result.is_err() {
        let _ = cx.db.execute_batch("ROLLBACK");
        if changed {
            let _ = write_atomic(&cx.index, original);
        }
        if moved {
            let _ = move_path(dst, src);
        }
    }
    result
}

fn codex_table_ok(cx: &Codex, table: &str) -> Result<bool> {
    Ok(match table.split_once('.') {
        Some((schema, name)) => cx.histories && has_table(&cx.db, schema, name)?,
        None => cx.states && has_table(&cx.db, "main", table)?,
    })
}

pub fn codex_delete(p: &Paths, sid: &str, path: &Path, force: bool) -> Result<String> {
    let cx = codex_open(p, sid, path)?;
    cx.db.execute_batch("BEGIN IMMEDIATE")?;
    let mut entry = None;
    let result = (|| -> Result<String> {
        if !force && now().saturating_sub(crate::history::modified(path)) < ACTIVE_SECONDS {
            bail!(ACTIVE);
        }
        let original = fs::read(&cx.index).unwrap_or_default();
        let (kept, matches) = split_index(&original, sid);
        let meta = lines(path).next().map(|r| r["payload"].clone()).unwrap_or_default();
        let mode = meta["history_mode"].as_str().unwrap_or("legacy");
        ensure!(meta["id"].as_str().is_none_or(|i| i == sid) && matches!(mode, "legacy" | "paginated"),
                "Unsupported Codex chat format. No changes made.");
        let mut thread_title = None;
        if codex_table_ok(&cx, "threads")? {
            if let Some(t) = select(&cx.db, "SELECT * FROM threads WHERE id=?", &[sid.into()])?.pop() {
                let same = t["rollout_path"].as_str().is_none_or(|r| Path::new(r) == path);
                let mode_ok = t["history_mode"].as_str().is_none_or(|m| matches!(m, "legacy" | "paginated"));
                ensure!(same && mode_ok, "Codex moved this chat. Refresh the list.");
                thread_title = t["title"].as_str().map(String::from);
            }
        }
        ensure!(mode != "paginated" || cx.histories, "Codex history database missing. No changes made.");
        let mut rows = Map::new();
        for (table, cond) in CODEX_TABLES {
            if codex_table_ok(&cx, table)? {
                let params = vec![sid.to_string(); cond.matches('?').count()];
                rows.insert(table.to_string(), json!(select(&cx.db, &format!("SELECT * FROM {table} WHERE {cond}"), &params)?));
            }
        }
        for (table, cond) in CODEX_TABLES.iter().rev() {
            if rows.contains_key(*table) {
                cx.db.execute(&format!("DELETE FROM {table} WHERE {cond}"), params_from_iter(vec![sid; cond.matches('?').count()]))?;
            }
        }
        let last = matches.split_inclusive(|b| *b == b'\n').next_back().map(|l| serde_json::from_slice::<V>(l).unwrap_or_default());
        let label = last
            .and_then(|v| v["thread_name"].as_str().map(String::from))
            .or(thread_title)
            .unwrap_or_else(|| sid.to_string());
        let id = new_id();
        let dir = p.trash().join(&id);
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        entry = Some(dir.clone());
        fs::write(dir.join("codex.json"), serde_json::to_vec(&json!({"rows":rows,"index":B64.encode(&matches)}))?)?;
        fs::write(dir.join("meta.json"), serde_json::to_vec(&json!({"kind":"conversation","label":label,"deleted":now_f(),
            "items":[],"codex":path,"project":format!("codex:{sid}")}))?)?;
        codex_commit(&cx, &original, &kept, path, &dir.join("rollout.jsonl"))?;
        Ok(id)
    })();
    if result.is_err() {
        let _ = cx.db.execute_batch("ROLLBACK");
        if let Some(e) = entry.filter(|e| !e.join("rollout.jsonl").exists()) {
            let _ = fs::remove_dir_all(e);
        }
    }
    result
}

fn codex_restore(p: &Paths, entry: &Path, meta: &V) -> Result<()> {
    let sid = string(&meta["project"]).trim_start_matches("codex:").to_string();
    let path = PathBuf::from(string(&meta["codex"]));
    let cx = codex_open(p, &sid, &path)?;
    cx.db.execute_batch("BEGIN IMMEDIATE")?;
    let result = (|| -> Result<()> {
        let original = fs::read(&cx.index).unwrap_or_default();
        let (_, matches) = split_index(&original, &sid);
        let elsewhere = ["sessions", "archived_sessions"].iter().any(|r| {
            walkdir::WalkDir::new(p.codex.join(r))
                .into_iter()
                .filter_map(Result::ok)
                .any(|e| e.file_name().to_string_lossy().ends_with(&format!("{sid}.jsonl")))
        });
        ensure!(!exists(&path) && matches.is_empty() && !elsewhere, "Codex already has this chat, so it wasn't overwritten");
        let saved: V = serde_json::from_slice(&fs::read(entry.join("codex.json"))?)?;
        let rows = saved["rows"].as_object().cloned().unwrap_or_default();
        ensure!(rows.keys().all(|k| CODEX_TABLES.iter().any(|(t, _)| t == k)), "Unsupported backup");
        for (table, _) in CODEX_TABLES {
            let Some(list) = rows.get(*table).and_then(V::as_array) else { continue };
            let (schema, name) = table.split_once('.').unwrap_or(("main", table));
            let cols = columns(&cx.db, schema, name)?;
            for r in list {
                let r = r.as_object().ok_or_else(|| anyhow!("Damaged backup"))?;
                ensure!(r.keys().all(|k| cols.contains(k)), "Codex changed its format. The backup was kept.");
                insert(&cx.db, table, r, &r.keys().collect::<Vec<_>>())?;
            }
        }
        let suffix = B64.decode(string(&saved["index"]))?;
        let mut updated = original.clone();
        if !suffix.is_empty() && !original.is_empty() && !original.ends_with(b"\n") {
            updated.push(b'\n');
        }
        updated.extend_from_slice(&suffix);
        fs::create_dir_all(path.parent().unwrap())?;
        codex_commit(&cx, &original, &updated, &entry.join("rollout.jsonl"), &path)
    })();
    if result.is_err() {
        let _ = cx.db.execute_batch("ROLLBACK");
    }
    result?;
    fs::remove_dir_all(entry)?;
    Ok(())
}

pub fn set_executable(path: &Path) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}
