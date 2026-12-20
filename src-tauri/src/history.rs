use anyhow::Result;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value as V};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
use walkdir::WalkDir;

pub fn string(v: &V) -> &str {
    v.as_str().unwrap_or("")
}
pub fn now() -> u64 {
    UNIX_EPOCH.elapsed().unwrap_or_default().as_secs()
}
fn modified(p: &Path) -> u64 {
    p.metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|d| d.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}
fn paths(root: &Path, depth: usize) -> impl Iterator<Item = PathBuf> {
    WalkDir::new(root)
        .max_depth(depth)
        .follow_root_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.depth() > 0 && !e.file_type().is_symlink())
        .map(|e| e.into_path())
}
fn lines(p: &Path) -> impl Iterator<Item = V> {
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
                    meta[key] = json!(value.trim().trim_matches('"'));
                }
            }
        }
    }
    json!({"name":name,"size":body.len(),"mtime":mtime,"meta":meta})
}

#[derive(Default)]
pub struct History {
    pub projects: BTreeMap<String, V>,
    pub messages: BTreeMap<(String, String), Vec<V>>,
    pub memories: BTreeMap<(String, String), String>,
    pub rules: Option<String>,
    pub rules_path: PathBuf,
    pub warnings: Vec<String>,
}
impl History {
    fn project(&mut self, id: &str, label: &str) -> &mut V {
        self.projects
            .entry(id.into())
            .or_insert_with(|| json!({"name":id,"label":label,"sessions":[],"memories":[]}))
    }
    fn add(&mut self, project: &str, label: &str, mut chat: V, messages: Vec<V>) {
        let id = string(&chat["id"]).to_string();
        let prompts: Vec<_> = messages
            .iter()
            .filter(|m| m["role"] == "user" && m["noise"] != true)
            .collect();
        let first = prompts.first().map_or("", |m| string(&m["text"]));
        chat["firstPrompt"] = json!(first.chars().take(300).collect::<String>());
        chat["userMessages"] = json!(prompts.len());
        if string(&chat["title"]).is_empty() {
            chat["title"] = json!(if first.is_empty() {
                id.clone()
            } else {
                first.chars().take(85).collect()
            });
        }
        chat["project"] = json!(project);
        chat["active"] = json!(now().saturating_sub(chat["mtime"].as_u64().unwrap_or(0)) < 120);
        if self
            .messages
            .insert((project.into(), id), messages)
            .is_none()
        {
            self.project(project, label)["sessions"]
                .as_array_mut()
                .unwrap()
                .push(chat);
        }
    }
    fn claude(&mut self, root: &Path) {
        for dir in paths(root, 1).filter(|p| p.is_dir()) {
            let project = dir.file_name().unwrap().to_string_lossy();
            let mut label = project.to_string();
            for path in paths(&dir, 1).filter(|p| p.extension().is_some_and(|x| x == "jsonl")) {
                let id = path.file_stem().unwrap().to_string_lossy();
                let mut messages = vec![];
                let mut chat = json!({"id":id,"source":"unknown","mtime":modified(&path),"size":path.metadata().map_or(0,|m|m.len())});
                for r in lines(&path) {
                    if r["isSidechain"] == true {
                        continue;
                    }
                    if label == project && r["cwd"].is_string() {
                        label = string(&r["cwd"]).into();
                    }
                    if r["timestamp"].is_string() {
                        if chat["created"].is_null() {
                            chat["created"] = r["timestamp"].clone();
                        }
                        chat["updated"] = r["timestamp"].clone();
                    }
                    match string(&r["entrypoint"]) {
                        "claude-vscode" => chat["source"] = json!("vscode"),
                        e if e.contains("desktop") || project.contains("-config-Claude-") => {
                            chat["source"] = json!("app")
                        }
                        "cli" if chat["source"] == "unknown" => chat["source"] = json!("terminal"),
                        _ => (),
                    }
                    let c = &r["message"]["content"];
                    match string(&r["type"]) {
                        "custom-title" => chat["customTitle"] = r["customTitle"].clone(),
                        "ai-title" => chat["title"] = r["aiTitle"].clone(),
                        "summary" if chat["title"].is_null() => {
                            chat["title"] = r["summary"].clone()
                        }
                        "bridge-session" => chat["remote"] = json!(true),
                        "user" if r["isMeta"] != true => {
                            let mut text = content(c);
                            for tag in ["ide_opened_file", "ide_selection", "system-reminder"] {
                                while let Some(a) = text.find(&format!("<{tag}>")) {
                                    let close = format!("</{tag}>");
                                    let Some(b) = text[a..].find(&close) else {
                                        break;
                                    };
                                    text.replace_range(a..a + b + close.len(), "");
                                }
                            }
                            let t = text.trim();
                            if !t.is_empty() {
                                messages.push(json!({"role":"user","text":t,"ts":r["timestamp"],"noise":t.starts_with("<task-notification")||t.starts_with("<local-command")||t.starts_with("<command-")}));
                            }
                        }
                        "assistant" => {
                            if let Some(parts) = c.as_array() {
                                for b in parts {
                                    match string(&b["type"]) {
                                        "text" => push(
                                            &mut messages,
                                            "assistant",
                                            string(&b["text"]),
                                            &r["timestamp"],
                                        ),
                                        "tool_use" => push(
                                            &mut messages,
                                            "tool",
                                            string(&b["name"]),
                                            &r["timestamp"],
                                        ),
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
                self.add(&project, &label, chat, messages);
            }
            self.project(&project, &label)["label"] = json!(label);
            for p in
                paths(&dir.join("memory"), 1).filter(|p| p.extension().is_some_and(|x| x == "md"))
            {
                if let Ok(body) = fs::read_to_string(&p) {
                    let name = p.file_name().unwrap().to_string_lossy().to_string();
                    self.project(&project, &label)["memories"]
                        .as_array_mut()
                        .unwrap()
                        .push(memory(&name, &body, modified(&p)));
                    self.memories.insert((project.to_string(), name), body);
                }
            }
        }
    }
    fn codex(&mut self, root: &Path) {
        let titles: BTreeMap<_, _> = lines(&root.join("session_index.jsonl"))
            .map(|r| (string(&r["id"]).to_owned(), r["thread_name"].clone()))
            .collect();
        for folder in ["sessions", "archived_sessions"] {
            for p in paths(&root.join(folder), 6) {
                let stem = p.file_stem().unwrap_or_default().to_string_lossy();
                if !stem.starts_with("rollout-") || p.extension().is_none_or(|x| x != "jsonl") {
                    continue;
                }
                let mut rows = lines(&p);
                let Some(header) = rows.next() else { continue };
                let meta = &header["payload"];
                if !meta["source"]["subagent"].is_null() {
                    continue;
                }
                let id = string(&meta["id"]);
                if id.is_empty() {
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
                self.add(&format!("codex:{id}"),meta["cwd"].as_str().unwrap_or("Codex"),json!({"id":id,"title":titles.get(id),"source":"codex","localOnly":true,"created":meta["timestamp"],"mtime":modified(&p),"size":p.metadata().map_or(0,|m|m.len()),"detail":if folder=="sessions"{""}else{"Archived"}}),messages);
            }
        }
    }
    fn antigravity(&mut self, base: &Path) {
        for variant in ["antigravity", "antigravity-ide", "antigravity-cli"] {
            let dir = base.join(variant);
            let mut groups = BTreeMap::<String, Vec<PathBuf>>::new();
            for p in paths(&dir.join("conversations"), 1).filter(|p| p.is_file()) {
                if matches!(
                    p.extension().and_then(|e| e.to_str()),
                    Some("pb" | "db" | "jsonl")
                ) {
                    groups
                        .entry(p.file_stem().unwrap().to_string_lossy().into())
                        .or_default()
                        .push(p);
                }
            }
            for folder in paths(&dir.join("brain"), 1).filter(|p| p.is_dir()) {
                for p in paths(&folder, 3).filter(|p| p.is_file()) {
                    if p.ends_with(".system_generated/logs/transcript.jsonl")
                        || p.extension().is_some_and(|x| x == "md")
                    {
                        groups
                            .entry(folder.file_name().unwrap().to_string_lossy().into())
                            .or_default()
                            .push(p);
                    }
                }
            }
            for (id, files) in groups {
                let mut messages = vec![];
                let mut size = 0;
                let mut mtime = 0;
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
                                let role = match r["role"]
                                    .as_str()
                                    .unwrap_or(string(&r["type"]))
                                    .to_ascii_lowercase()
                                    .as_str()
                                {
                                    "user" | "user_input" => "user",
                                    "assistant" | "model" | "planner_response" => "assistant",
                                    _ => continue,
                                };
                                let body = content(&r["content"]);
                                let text = if body.is_empty() {
                                    r["text"].as_str().unwrap_or(string(&r["message"]))
                                } else {
                                    &body
                                };
                                push(&mut messages, role, text, &r["created_at"]);
                            }
                        }
                        _ => (),
                    }
                }
                if messages.is_empty() {
                    push(
                        &mut messages,
                        "info",
                        "Only binary history is available. Open this chat in Antigravity.",
                        &V::Null,
                    );
                }
                self.add(&format!("antigravity:{variant}:{id}"),"Antigravity",json!({"id":id,"source":"antigravity","localOnly":true,"mtime":mtime,"size":size}),messages);
            }
        }
    }
    fn opencode(&mut self, p: &Path) -> Result<()> {
        let c = Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut sessions=c.prepare("SELECT s.id,s.project_id,coalesce(p.worktree,s.directory),s.title,s.time_created,s.time_updated FROM session_v2 s LEFT JOIN project p ON s.project_id=p.id WHERE s.parent_id IS NULL")?;
        let mut parts=c.prepare("SELECT m.type,m.time_created,m.data,p.type,p.data FROM session_message m LEFT JOIN session_part p ON p.message_id=m.id AND p.session_id=m.session_id WHERE m.session_id=? ORDER BY m.seq,p.ordinal")?;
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
                            Some("tool") => push(&mut msgs, "tool", string(&b["name"]), &ts),
                            None => push(&mut msgs, "assistant", &content(&d["content"]), &ts),
                            _ => (),
                        }
                    }
                    _ => (),
                }
            }
            self.add(&format!("opencode:{}",r.get::<_,String>(1)?),&r.get::<_,String>(2)?,json!({"id":id,"source":"opencode","title":r.get::<_,Option<String>>(3)?,"created":r.get::<_,i64>(4)?/1000,"mtime":r.get::<_,i64>(5)?/1000,"size":size,"model":model}),msgs);
        }
        Ok(())
    }
    pub fn scan(home: &Path, codex: &Path, data: &Path, config: &Path) -> Self {
        let mut h = Self::default();
        h.claude(&home.join(".claude/projects"));
        h.codex(codex);
        h.antigravity(&home.join(".gemini"));
        let db = data.join("opencode/opencode.db");
        if db.is_file() {
            if let Err(err) = h.opencode(&db) {
                h.warnings.push(format!("OpenCode: {err}"));
            }
        }
        h.rules_path = config.join("opencode/AGENTS.md");
        h.rules = fs::read_to_string(&h.rules_path).ok();
        h
    }
}
