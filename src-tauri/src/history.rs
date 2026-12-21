//! Reads chats and memories from every supported assistant. Nothing here writes to disk.
use anyhow::{anyhow, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value as V};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
use walkdir::WalkDir;

/// A chat written to this recently may still be open in its app.
pub const ACTIVE_SECONDS: u64 = 120;

/// Where every assistant keeps its data, and where this app keeps its own.
#[derive(Clone, Debug)]
pub struct Paths {
    pub projects: PathBuf,
    pub file_history: PathBuf,
    pub codex: PathBuf,
    pub gemini: PathBuf,
    pub oc_db: PathBuf,
    pub oc_rules: PathBuf,
    /// The manager's own folder: trash and local titles. Same place the earlier Python app used.
    pub data: PathBuf,
}
impl Paths {
    pub fn from_env() -> Result<Self> {
        let home = env::home_dir().ok_or_else(|| anyhow!("No home directory"))?;
        let dir = |key: &str, fallback: &str| {
            env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(fallback))
        };
        let xdg_data = dir("XDG_DATA_HOME", ".local/share");
        let xdg_config = dir("XDG_CONFIG_HOME", ".config");
        Ok(Self {
            projects: home.join(".claude/projects"),
            file_history: home.join(".claude/file-history"),
            codex: dir("CODEX_HOME", ".codex"),
            gemini: home.join(".gemini"),
            oc_db: xdg_data.join("opencode/opencode.db"),
            oc_rules: xdg_config.join("opencode/AGENTS.md"),
            data: home.join(".local/share/claude-manager"),
        })
    }
    #[cfg(test)]
    pub fn under(root: &Path) -> Self {
        Self {
            projects: root.join(".claude/projects"),
            file_history: root.join(".claude/file-history"),
            codex: root.join(".codex"),
            gemini: root.join(".gemini"),
            oc_db: root.join("data/opencode/opencode.db"),
            oc_rules: root.join("config/opencode/AGENTS.md"),
            data: root.join("manager"),
        }
    }
    pub fn trash(&self) -> PathBuf {
        self.data.join("trash")
    }
    pub fn prefs(&self) -> PathBuf {
        self.data.join("organization.sqlite")
    }
}

pub fn string(v: &V) -> &str {
    v.as_str().unwrap_or("")
}
pub fn now() -> u64 {
    UNIX_EPOCH.elapsed().unwrap_or_default().as_secs()
}
pub fn now_f() -> f64 {
    UNIX_EPOCH.elapsed().unwrap_or_default().as_secs_f64()
}
pub fn modified(p: &Path) -> u64 {
    p.metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|d| d.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}
pub fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(c),
        })
}
pub fn sha_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}
fn paths(root: &Path, depth: usize) -> impl Iterator<Item = PathBuf> {
    WalkDir::new(root)
        .max_depth(depth)
        .follow_root_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.depth() > 0 && !e.file_type().is_symlink())
        .map(|e| e.into_path())
}
pub fn dir_size(p: &Path) -> u64 {
    paths(p, usize::MAX)
        .filter_map(|p| p.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}
pub fn lines(p: &Path) -> impl Iterator<Item = V> {
    fs::File::open(p)
        .into_iter()
        .flat_map(|f| BufReader::new(f).lines().map_while(Result::ok))
        .filter_map(|s| serde_json::from_str(&s).ok())
}
fn parse(s: &str) -> V {
    serde_json::from_str(s).unwrap_or_default()
}
fn content(v: &V) -> String {
    if let Some(a) = v.as_array() {
        a.iter()
            .filter(|b| b["type"] == "text")
            .map(|b| string(&b["text"]))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        string(v).into()
    }
}
fn push(messages: &mut Vec<V>, role: &str, text: &str, ts: &V) {
    if !text.trim().is_empty() {
        messages.push(json!({"role":role,"text":text.trim(),"ts":ts}));
    }
}
pub fn memory(name: &str, body: &str, mtime: u64) -> V {
    let mut meta = json!({});
    if body.starts_with("---") {
        for line in body.lines().skip(1).take_while(|l| l.trim() != "---") {
            if let Some((key, value)) = line.trim().split_once(':') {
                if matches!(key, "name" | "type" | "description") {
                    meta[key] = json!(value.trim());
                }
            }
        }
    }
    json!({"name":name,"size":body.len(),"mtime":mtime,"meta":meta})
}

/// Claude Code names project folders after their path with '/', '.', '_' and '-' all turned into '-'.
/// Find the real folder on disk when it still exists.
pub fn decode_folder(name: &str) -> String {
    if name.contains("-config-Claude-") {
        return "Claude app scratch workspace".into();
    }
    let parts: Vec<&str> = name.trim_start_matches('-').split('-').collect();
    fn candidates(chunk: &[&str]) -> Vec<String> {
        let mut out = vec![];
        if chunk.len() > 1 && chunk[0].is_empty() {
            for sep in ["-", "_", "."] {
                out.push(format!(".{}", chunk[1..].join(sep)));
            }
        }
        for sep in ["-", "_", "."] {
            out.push(chunk.join(sep));
        }
        out
    }
    fn walk(base: &Path, parts: &[&str], i: usize) -> Option<PathBuf> {
        if i == parts.len() {
            return Some(base.into());
        }
        for j in (i + 1..=parts.len()).rev() {
            for cand in candidates(&parts[i..j]) {
                let p = base.join(&cand);
                if !cand.is_empty() && p.is_dir() {
                    if let Some(found) = walk(&p, parts, j) {
                        return Some(found);
                    }
                }
            }
        }
        None
    }
    walk(Path::new("/"), &parts, 0)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| format!("/{}", name.trim_start_matches('-').replace('-', "/")))
}

/// Titles and hidden flags the manager keeps for chats whose own app has no rename (Codex, Antigravity).
pub type Prefs = BTreeMap<String, (Option<String>, bool)>;
pub fn read_prefs(path: &Path) -> Prefs {
    let read = || -> rusqlite::Result<Prefs> {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut q = db.prepare("SELECT project, title, hidden FROM prefs")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get::<_, Option<bool>>(2)?.unwrap_or(false)))))?;
        rows.collect()
    };
    if path.is_file() { read().unwrap_or_default() } else { Prefs::new() }
}

#[derive(Default)]
pub struct History {
    pub projects: BTreeMap<String, V>,
    pub messages: BTreeMap<(String, String), Vec<V>>,
    pub warnings: Vec<String>,
    /// Codex chat id -> its rollout file, for deleting.
    pub codex_files: BTreeMap<String, PathBuf>,
}
impl History {
    fn project(&mut self, id: &str, label: &str) -> &mut V {
        self.projects
            .entry(id.into())
            .or_insert_with(|| json!({"name":id,"label":label,"sessions":[],"memories":[]}))
    }
    fn add(&mut self, project: &str, label: &str, mut chat: V, messages: Vec<V>, prefs: &Prefs) {
        let id = string(&chat["id"]).to_string();
        let prompts: Vec<_> = messages
            .iter()
            .filter(|m| m["role"] == "user" && m["noise"] != true)
            .collect();
        let first = prompts.first().map_or("", |m| string(&m["text"]));
        chat["firstPrompt"] = json!(first.chars().take(300).collect::<String>());
        chat["userMessages"] = json!(prompts.len());
        if let Some((title, hidden)) = prefs.get(project) {
            if let Some(t) = title.as_deref().filter(|t| !t.is_empty()) {
                chat["title"] = json!(t);
                chat["customTitle"] = json!(t);
            }
            chat["hidden"] = json!(hidden);
        }
        if string(&chat["title"]).is_empty() {
            chat["title"] = json!(if first.is_empty() { "(untitled)".to_string() } else { first.chars().take(85).collect() });
        }
        chat["project"] = json!(project);
        if chat["active"].is_null() {
            chat["active"] = json!(now().saturating_sub(chat["mtime"].as_u64().unwrap_or(0)) < ACTIVE_SECONDS);
        }
        if self.messages.insert((project.into(), id), messages).is_none() {
            self.project(project, label)["sessions"].as_array_mut().unwrap().push(chat);
        }
    }
    fn claude(&mut self, root: &Path) {
        for dir in paths(root, 1).filter(|p| p.is_dir()) {
            let project = dir.file_name().unwrap().to_string_lossy().to_string();
            let mut label: Option<String> = None;
            for path in paths(&dir, 1).filter(|p| p.extension().is_some_and(|x| x == "jsonl") && p.is_file()) {
                let id = path.file_stem().unwrap().to_string_lossy().to_string();
                let side = path.with_extension("");
                let size = path.metadata().map_or(0, |m| m.len()) + if side.is_dir() { dir_size(&side) } else { 0 };
                let mut messages = vec![];
                let mut chat = json!({"id":id,"source":"unknown","mtime":modified(&path),"size":size});
                for r in lines(&path) {
                    if r["isSidechain"] == true {
                        continue;
                    }
                    if label.is_none() && r["cwd"].is_string() {
                        label = Some(string(&r["cwd"]).into());
                    }
                    if r["timestamp"].is_string() {
                        if chat["created"].is_null() {
                            chat["created"] = r["timestamp"].clone();
                        }
                        chat["updated"] = r["timestamp"].clone();
                    }
                    match string(&r["entrypoint"]) {
                        "claude-vscode" => chat["source"] = json!("vscode"),
                        e if e.contains("desktop") || project.contains("-config-Claude-") => chat["source"] = json!("app"),
                        "cli" if chat["source"] == "unknown" => chat["source"] = json!("terminal"),
                        _ => (),
                    }
                    let c = &r["message"]["content"];
                    match string(&r["type"]) {
                        "custom-title" => chat["customTitle"] = r["customTitle"].clone(),
                        "ai-title" => chat["title"] = r["aiTitle"].clone(),
                        "summary" if chat["title"].is_null() => chat["title"] = r["summary"].clone(),
                        "bridge-session" => chat["remote"] = json!(true),
                        "user" if r["isMeta"] != true => {
                            let mut text = content(c);
                            for tag in ["ide_opened_file", "ide_selection", "system-reminder"] {
                                while let Some(a) = text.find(&format!("<{tag}>")) {
                                    let close = format!("</{tag}>");
                                    let Some(b) = text[a..].find(&close) else { break };
                                    text.replace_range(a..a + b + close.len(), "");
                                }
                            }
                            let t = text.trim();
                            if !t.is_empty() {
                                let noise = ["<task-notification", "<local-command", "<command-", "This session is being continued"]
                                    .iter()
                                    .any(|p| t.starts_with(p));
                                messages.push(json!({"role":"user","text":t,"ts":r["timestamp"],"noise":noise}));
                            }
                        }
                        "assistant" => {
                            if let Some(parts) = c.as_array() {
                                for b in parts {
                                    match string(&b["type"]) {
                                        "text" => push(&mut messages, "assistant", string(&b["text"]), &r["timestamp"]),
                                        "tool_use" => {
                                            let i = &b["input"];
                                            let hint = ["description", "file_path", "command", "pattern", "url"]
                                                .iter()
                                                .find_map(|k| i[*k].as_str())
                                                .unwrap_or("");
                                            let hint: String = hint.chars().take(200).collect();
                                            push(&mut messages, "tool", &format!("{}: {hint}", string(&b["name"])), &r["timestamp"])
                                        }
                                        _ => (),
                                    }
                                }
                            } else {
                                push(&mut messages, "assistant", string(c), &r["timestamp"]);
                            }
                        }
                        _ => (),
                    }
                }
                if chat["customTitle"].is_string() {
                    chat["title"] = chat["customTitle"].clone();
                }
                let l = label.clone().unwrap_or_else(|| decode_folder(&project));
                self.add(&project, &l, chat, messages, &Prefs::new());
            }
            let label = label.unwrap_or_else(|| decode_folder(&project));
            self.project(&project, &label)["label"] = json!(label);
            for p in paths(&dir.join("memory"), 1).filter(|p| p.extension().is_some_and(|x| x == "md") && p.is_file()) {
                if let Ok(body) = fs::read_to_string(&p) {
                    let name = p.file_name().unwrap().to_string_lossy().to_string();
                    self.project(&project, &label)["memories"]
                        .as_array_mut()
                        .unwrap()
                        .push(memory(&name, &body, modified(&p)));
                }
            }
        }
    }
    fn codex(&mut self, root: &Path, prefs: &Prefs) {
        let titles: BTreeMap<_, _> = lines(&root.join("session_index.jsonl"))
            .map(|r| (string(&r["id"]).to_owned(), r["thread_name"].clone()))
            .collect();
        for folder in ["sessions", "archived_sessions"] {
            for p in paths(&root.join(folder), 6) {
                let stem = p.file_stem().unwrap_or_default().to_string_lossy().to_string();
                if !stem.starts_with("rollout-") || p.extension().is_none_or(|x| x != "jsonl") || !p.is_file() {
                    continue;
                }
                let id = &stem[stem.len().saturating_sub(36)..];
                if !is_uuid(id) {
                    continue;
                }
                let mut rows = lines(&p);
                let Some(header) = rows.next() else { continue };
                let meta = &header["payload"];
                if !meta["source"]["subagent"].is_null() {
                    continue;
                }
                let mut messages = vec![];
                for r in rows.filter(|r| r["type"] == "event_msg") {
                    let e = &r["payload"];
                    let role = match string(&e["type"]) {
                        "user_message" => "user",
                        "agent_message" => "assistant",
                        _ => continue,
                    };
                    push(&mut messages, role, string(&e["message"]), &r["timestamp"]);
                }
                self.codex_files.insert(id.into(), p.clone());
                let title = titles.get(id).cloned().unwrap_or(V::Null);
                self.add(
                    &format!("codex:{id}"),
                    meta["cwd"].as_str().unwrap_or("Codex"),
                    json!({"id":id,"title":title,"source":"codex","created":meta["timestamp"],"mtime":modified(&p),
                           "size":p.metadata().map_or(0,|m|m.len()),"detail":if folder=="sessions"{""}else{"Archived"}}),
                    messages,
                    prefs,
                );
            }
        }
    }
    fn antigravity(&mut self, base: &Path, prefs: &Prefs) {
        for variant in ["antigravity", "antigravity-ide", "antigravity-cli"] {
            let dir = base.join(variant);
            let mut groups = BTreeMap::<String, Vec<PathBuf>>::new();
            for p in paths(&dir.join("conversations"), 1).filter(|p| p.is_file()) {
                if matches!(p.extension().and_then(|e| e.to_str()), Some("pb" | "db" | "jsonl")) {
                    groups.entry(p.file_stem().unwrap().to_string_lossy().into()).or_default().push(p);
                }
            }
            for folder in paths(&dir.join("brain"), 1).filter(|p| p.is_dir()) {
                for p in paths(&folder, 3).filter(|p| p.is_file()) {
                    if p.ends_with(".system_generated/logs/transcript.jsonl") || p.extension().is_some_and(|x| x == "md") {
                        groups.entry(folder.file_name().unwrap().to_string_lossy().into()).or_default().push(p);
                    }
                }
            }
            for (name, files) in groups {
                let mut messages = vec![];
                let (mut size, mut mtime) = (0, 0);
                for p in files {
                    size += p.metadata().map_or(0, |m| m.len());
                    mtime = mtime.max(modified(&p));
                    match p.extension().and_then(|e| e.to_str()) {
                        Some("md") => {
                            if let Ok(body) = fs::read_to_string(&p) {
                                push(&mut messages, "artifact", &body, &V::Null);
                            }
                        }
                        Some("jsonl") => {
                            for r in lines(&p) {
                                let role = match r["role"].as_str().unwrap_or(string(&r["type"])).to_ascii_lowercase().as_str() {
                                    "user" | "user_input" => "user",
                                    "assistant" | "model" | "planner_response" => "assistant",
                                    _ => continue,
                                };
                                let body = content(&r["content"]);
                                let mut text = if body.is_empty() { r["text"].as_str().unwrap_or(string(&r["message"])).to_string() } else { body };
                                if let (Some(a), Some(b)) = (text.find("<USER_REQUEST>"), text.find("</USER_REQUEST>")) {
                                    if a < b {
                                        text = text[a + 14..b].trim().to_string();
                                    }
                                }
                                push(&mut messages, role, &text, &r["created_at"]);
                            }
                        }
                        _ => (),
                    }
                }
                if messages.is_empty() {
                    push(&mut messages, "info", "Only binary history is available. Open this chat in Antigravity.", &V::Null);
                }
                // Same id scheme as the earlier Python app, so saved titles and hidden flags carry over.
                let id = sha_hex(format!("{variant}/{name}").as_bytes());
                self.add(
                    &format!("antigravity:{id}"),
                    "Antigravity",
                    json!({"id":id,"source":"antigravity","mtime":mtime,"size":size,"active":false}),
                    messages,
                    prefs,
                );
            }
        }
    }
    fn opencode(&mut self, p: &Path) -> Result<()> {
        let c = Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut sessions = c.prepare("SELECT s.id,s.project_id,coalesce(p.worktree,s.directory),s.title,s.time_created,s.time_updated FROM session_v2 s LEFT JOIN project p ON s.project_id=p.id WHERE s.parent_id IS NULL")?;
        let mut parts = c.prepare("SELECT m.type,m.time_created,m.data,p.type,p.data FROM session_message m LEFT JOIN session_part p ON p.message_id=m.id AND p.session_id=m.session_id WHERE m.session_id=? ORDER BY m.seq,p.ordinal")?;
        let mut rows = sessions.query([])?;
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let mut msgs = vec![];
            let mut size = 0;
            let mut model = V::Null;
            let mut items = parts.query([&id])?;
            while let Some(m) = items.next()? {
                let ts = json!(m.get::<_, i64>(1)? / 1000);
                let data: String = m.get(2)?;
                let part = m.get::<_, Option<String>>(4)?.unwrap_or_default();
                size += data.len() + part.len();
                let d = parse(&data);
                let b = parse(&part);
                match m.get::<_, String>(0)?.as_str() {
                    "user" => push(&mut msgs, "user", string(&d["text"]), &ts),
                    "assistant" => {
                        if d["model"]["id"].is_string() {
                            model = d["model"]["id"].clone();
                        }
                        match m.get::<_, Option<String>>(3)?.as_deref() {
                            Some("text") => push(&mut msgs, "assistant", string(&b["text"]), &ts),
                            Some("tool") => {
                                let i = &b["state"]["input"];
                                let hint = ["description", "path", "filePath", "command", "pattern", "url"]
                                    .iter()
                                    .find_map(|k| i[*k].as_str())
                                    .unwrap_or("");
                                push(&mut msgs, "tool", &format!("{}: {hint}", string(&b["name"])), &ts)
                            }
                            None => push(&mut msgs, "assistant", &content(&d["content"]), &ts),
                            _ => (),
                        }
                    }
                    _ => (),
                }
            }
            self.add(
                &format!("opencode:{}", r.get::<_, String>(1)?),
                &r.get::<_, String>(2)?,
                json!({"id":id,"source":"opencode","title":r.get::<_,Option<String>>(3)?,"created":r.get::<_,i64>(4)?/1000,
                       "mtime":r.get::<_,i64>(5)?/1000,"size":size,"model":model}),
                msgs,
                &Prefs::new(),
            );
        }
        Ok(())
    }
    pub fn scan(paths: &Paths) -> Self {
        let prefs = read_prefs(&paths.prefs());
        let mut h = Self::default();
        h.claude(&paths.projects);
        h.codex(&paths.codex, &prefs);
        h.antigravity(&paths.gemini, &prefs);
        if paths.oc_db.is_file() {
            if let Err(err) = h.opencode(&paths.oc_db) {
                h.warnings.push(format!("OpenCode: {err}"));
            }
        }
        h
    }
}
