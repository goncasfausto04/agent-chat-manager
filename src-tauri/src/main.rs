#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod history;
use anyhow::{anyhow, bail, ensure, Result};
use history::{memory, now, string, History};
use serde_json::{json, Value as V};
use std::{collections::BTreeMap, env, path::PathBuf, sync::Mutex};
use tauri::Manager;

fn scan() -> Result<History> {
    let home = env::home_dir().ok_or_else(|| anyhow!("No home directory"))?;
    let dir = |key: &str, fallback: &str| {
        env::var_os(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(fallback))
    };
    Ok(History::scan(
        &home,
        &dir("CODEX_HOME", ".codex"),
        &dir("XDG_DATA_HOME", ".local/share"),
        &dir("XDG_CONFIG_HOME", ".config"),
    ))
}

struct Removed {
    info: V,
    item: V,
    body: Option<String>,
}
#[derive(Default)]
struct Preview {
    history: History,
    trash: BTreeMap<String, Removed>,
    serial: u64,
}

impl Preview {
    fn list(&self) -> V {
        let h = &self.history;
        let rules = &h.rules;
        json!({"smokeTest":env::args().any(|arg|arg=="--smoke-test"),"projects":h.projects.values().collect::<Vec<_>>(),"warnings":h.warnings,
 "trash":self.trash.values().rev().map(|t|&t.info).collect::<Vec<_>>(),
 "opencode":{"rules":{"available":h.rules_path.parent().is_some_and(|p|p.exists()),"exists":rules.is_some(),"size":rules.as_ref().map_or(0,String::len),"path":h.rules_path}}})
    }
    fn remove(&mut self, project: &str, item: V, body: Option<String>) -> String {
        self.serial += 1;
        let id = format!("{:016}", self.serial);
        let (kind, label) = if body.is_some() {
            ("memory", &item["name"])
        } else {
            ("conversation", &item["title"])
        };
        let info = json!({"id":id,"kind":kind,"label":label,"project":project,"deleted":now()});
        self.trash.insert(id.clone(), Removed { info, item, body });
        id
    }
    fn entries(&mut self, p: &str, k: &str) -> Result<&mut Vec<V>> {
        self.history
            .projects
            .get_mut(p)
            .and_then(|v| v[k].as_array_mut())
            .ok_or_else(|| anyhow!("Unknown project"))
    }
    fn restore(&mut self, id: &str) -> Result<()> {
        let t = self
            .trash
            .get(id)
            .ok_or_else(|| anyhow!("Missing trash item"))?;
        let project = string(&t.info["project"]).to_owned();
        let name = string(&t.item["name"]).to_owned();
        if project == "opencode-global" {
            ensure!(self.history.rules.is_none(), "Rules already exist");
            self.history.rules = t.body.clone();
        } else {
            let key = (project.clone(), name);
            if let Some(text) = &t.body {
                ensure!(
                    !self.history.memories.contains_key(&key),
                    "Memory already exists"
                );
                self.history.memories.insert(key, text.clone());
            }
            let field = if t.body.is_some() {
                "memories"
            } else {
                "sessions"
            };
            let item = t.item.clone();
            self.entries(&project, field)?.push(item);
        }
        self.trash.remove(id);
        Ok(())
    }
    fn handle(&mut self, route: &str, b: V) -> Result<V> {
        let p = string(&b["project"]);
        let id = string(&b["id"]);
        let name = string(&b["name"]);
        let mem = (p.to_string(), name.to_string());
        match route {
            "/api/all" => return Ok(self.list()),
            "/api/conversation" => {
                return Ok(
                    json!({"messages":self.history.messages.get(&(p.into(),id.into())).ok_or_else(||anyhow!("Chat unavailable"))?}),
                )
            }
            "/api/rename-session" | "/api/visibility" => {
                let chat = self
                    .entries(p, "sessions")?
                    .iter_mut()
                    .find(|s| s["id"] == id)
                    .ok_or_else(|| anyhow!("Missing chat"))?;
                if route.ends_with("visibility") {
                    chat["hidden"] = b["hidden"].clone();
                } else {
                    let title = string(&b["title"]).trim();
                    ensure!(!title.is_empty(), "Title required");
                    chat["title"] = json!(title);
                    chat["customTitle"] = json!(title);
                }
            }
            "/api/delete-sessions" => {
                let mut ids = vec![];
                let mut deleted = vec![];
                let mut active = vec![];
                for request in b["items"]
                    .as_array()
                    .ok_or_else(|| anyhow!("No selection"))?
                {
                    let project = string(&request["project"]);
                    let rows = self.entries(project, "sessions")?;
                    if let Some(pos) = rows.iter().position(|v| v["id"] == request["id"]) {
                        if rows[pos]["active"] == true && b["force"] != true {
                            active.push(request["id"].clone());
                            continue;
                        }
                        let item = rows.remove(pos);
                        ids.push(self.remove(project, item, None));
                        deleted.push(request["id"].clone());
                    }
                }
                return Ok(json!({"deleted":deleted,"active":active,"trash":ids}));
            }
            "/api/memory" => {
                return Ok(
                    json!({"content":self.history.memories.get(&mem).ok_or_else(||anyhow!("Missing memory"))?}),
                )
            }
            "/api/save-memory" => {
                let body = string(&b["content"]);
                let rows = self.entries(p, "memories")?;
                let new = memory(name, body, now());
                if let Some(old) = rows.iter_mut().find(|v| v["name"] == name) {
                    ensure!(b["create"] != true, "Memory already exists");
                    *old = new;
                } else {
                    rows.push(new);
                }
                self.history.memories.insert(mem, body.to_string());
            }
            "/api/delete-memory" => {
                let entries = self.entries(p, "memories")?;
                let i = entries
                    .iter()
                    .position(|v| v["name"] == name)
                    .ok_or_else(|| anyhow!("Missing memory"))?;
                let entry = entries.remove(i);
                let body = self.history.memories.remove(&mem);
                return Ok(json!({"trash":[self.remove(p,entry,body)]}));
            }
            "/api/oc-rules" => {
                return Ok(json!({"content":self.history.rules.as_deref().unwrap_or("")}))
            }
            "/api/save-oc-rules" => self.history.rules = Some(string(&b["content"]).into()),
            "/api/delete-oc-rules" => {
                let body = self
                    .history
                    .rules
                    .take()
                    .ok_or_else(|| anyhow!("Missing rules"))?;
                return Ok(
                    json!({"trash":[self.remove("opencode-global",json!({"name":"AGENTS.md"}),Some(body))]}),
                );
            }
            "/api/trash/restore" => self.restore(id)?,
            "/api/trash/purge" => {
                if id.is_empty() {
                    self.trash.clear()
                } else {
                    self.trash.remove(id);
                }
            }
            _ => bail!("Unsupported preview action"),
        }
        Ok(json!({"ok":true}))
    }
}

type State = Mutex<Option<Preview>>;
#[tauri::command]
async fn request(app: tauri::AppHandle, route: String, payload: V) -> Result<V, String> {
    if route == "/preview-ready" {
        if env::args().any(|arg| arg == "--smoke-test") {
            println!("Preview rendered: {} rows", payload["rows"]);
            app.exit(0);
        }
        return Ok(V::Null);
    }
    tauri::async_runtime::spawn_blocking(move || -> Result<V> {
        let state = app.state::<State>();
        let mut guard = state.lock().map_err(|_| anyhow!("Reopen the preview"))?;
        if guard.is_none() || route == "/api/reset" {
            *guard = Some(Preview {
                history: scan()?,
                ..Default::default()
            });
        }
        if route == "/api/reset" {
            return Ok(json!({"ok":true}));
        }
        guard.as_mut().unwrap().handle(&route, payload)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

fn main() {
    if env::args().any(|a| a == "--summary") {
        let h = scan().expect("Reading history");
        let mut counts = BTreeMap::new();
        for p in h.projects.values() {
            for s in p["sessions"].as_array().unwrap() {
                *counts.entry(string(&s["source"])).or_insert(0) += 1;
            }
        }
        println!(
            "Chats {counts:?}, memories {}, warnings {}",
            h.memories.len(),
            h.warnings.len()
        );
        return;
    }
    tauri::Builder::default()
        .manage(State::new(None))
        .invoke_handler(tauri::generate_handler![request])
        .run(tauri::generate_context!())
        .expect("Starting Agent Chat Manager");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn preview_roundtrip() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let claude = root.join(".claude/projects/example");
        fs::create_dir_all(claude.join("memory"))?;
        let transcript = claude.join("first.jsonl");
        let original = r#"{"type":"user","entrypoint":"cli","message":{"content":"Hello"}}"#;
        fs::write(&transcript, original)?;
        fs::write(claude.join("memory/test.md"), "original")?;
        fs::create_dir_all(root.join("sessions"))?;
        fs::write(
            root.join("sessions/rollout-id.jsonl"),
            r#"{"type":"session_meta","payload":{"id":"id","cwd":"/sample"}}
{"type":"event_msg","payload":{"type":"user_message","message":"hi"}}
{"partial":"#,
        )?;
        let mut app = Preview {
            history: History::scan(root, root, root, root),
            ..Default::default()
        };
        let item = json!({"project":"example","id":"first"});
        assert_eq!(
            app.handle("/api/conversation", item.clone())?["messages"][0]["text"],
            "Hello"
        );
        let items = json!([item,{"project":"codex:id","id":"id"}]);
        let deleted = app.handle("/api/delete-sessions", json!({"items":items,"force":true}))?;
        assert_eq!(deleted["trash"].as_array().unwrap().len(), 2);
        for id in deleted["trash"].as_array().unwrap() {
            app.handle("/api/trash/restore", json!({"id":id}))?;
        }
        assert_eq!(
            app.history.projects["example"]["sessions"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let mem = json!({"project":"example","name":"test.md","content":"new"});
        app.handle("/api/save-memory", mem.clone())?;
        let removed = app.handle("/api/delete-memory", mem.clone())?;
        app.restore(string(&removed["trash"][0]))?;
        assert_eq!(app.handle("/api/memory", mem)?["content"], "new");
        assert_eq!(fs::read_to_string(transcript)?, original);
        assert_eq!(
            fs::read_to_string(claude.join("memory/test.md"))?,
            "original"
        );
        Ok(())
    }
    #[test]
    fn other_providers() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let log = root.join(".gemini/antigravity-cli/brain/sample/.system_generated/logs");
        fs::create_dir_all(&log)?;
        fs::write(
            log.join("transcript.jsonl"),
            r#"{"type":"USER_INPUT","content":"test"}"#,
        )?;
        fs::create_dir_all(root.join("opencode"))?;
        let db = rusqlite::Connection::open(root.join("opencode/opencode.db"))?;
        db.execute_batch(
            "CREATE TABLE project(id,worktree);
 CREATE TABLE session_v2(id,project_id,directory,title,time_created,time_updated,parent_id);
 CREATE TABLE session_message(session_id,id,type,seq,data,time_created);
 CREATE TABLE session_part(session_id,message_id,type,ordinal,data);
 INSERT INTO session_v2 VALUES('s','p','/example','test',1000,2000,NULL);
 INSERT INTO session_message VALUES('s','m','user',1,'{\"text\":\"sample\"}',1000);",
        )?;
        let history = History::scan(root, root, root, root);
        assert!(history.warnings.is_empty());
        assert_eq!(history.messages.len(), 2);
        assert_eq!(
            history.messages[&("opencode:p".into(), "s".into())][0]["text"],
            "sample"
        );
        Ok(())
    }
}
