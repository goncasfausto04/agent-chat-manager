#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod history;
mod ops;
mod update;
use anyhow::{anyhow, bail, Result};
use history::{string, History, Paths};
use serde_json::{json, Value as V};
use std::{collections::BTreeMap, env, sync::Mutex};
use tauri::Manager;

/// The app's state: where things live, and the last scan (used to look chats up between scans).
struct App {
    paths: Paths,
    history: History,
}

impl App {
    fn new(paths: Paths) -> Self {
        let history = History::scan(&paths);
        Self { paths, history }
    }
    fn rescan(&mut self) {
        self.history = History::scan(&self.paths);
    }
    fn list(&mut self) -> V {
        self.rescan();
        let h = &self.history;
        json!({"smokeTest": env::args().any(|a| a == "--smoke-test"),
               "projects": h.projects.values().collect::<Vec<_>>(),
               "warnings": h.warnings,
               "trash": ops::trash_list(&self.paths),
               "opencode": {"available": self.paths.oc_db.is_file(), "rules": ops::rules_info(&self.paths)}})
    }
    fn chat(&self, project: &str, id: &str) -> Option<&V> {
        self.history.projects.get(project)?["sessions"].as_array()?.iter().find(|s| s["id"] == id)
    }
    fn delete_chat(&self, project: &str, id: &str, force: bool) -> Result<String> {
        let p = &self.paths;
        let kind = project.split_once(':').map_or("", |(k, _)| k);
        match kind {
            "codex" => {
                let path = self.history.codex_files.get(id).ok_or_else(|| anyhow!("This chat no longer exists"))?;
                ops::codex_delete(p, id, path, force)
            }
            "antigravity" => bail!("Antigravity chats can only be hidden"),
            "opencode" => ops::oc_delete(p, id, force),
            _ => {
                let title = self.chat(project, id).map_or(id, |s| string(&s["title"]));
                ops::claude_delete(p, project, id, force, title)
            }
        }
    }
    fn handle(&mut self, route: &str, b: &V) -> Result<V> {
        let p = &self.paths;
        let (project, id, name) = (string(&b["project"]), string(&b["id"]), string(&b["name"]));
        let local = project.starts_with("codex:") || project.starts_with("antigravity:");
        match route {
            "/api/all" => return Ok(self.list()),
            "/api/conversation" => {
                if !self.history.messages.contains_key(&(project.into(), id.into())) {
                    self.rescan();
                }
                let m = self.history.messages.get(&(project.into(), id.into())).ok_or_else(|| anyhow!("This chat no longer exists"))?;
                return Ok(json!({"messages": m}));
            }
            "/api/rename-session" => {
                let title = string(&b["title"]);
                if local {
                    self.chat(project, id).ok_or_else(|| anyhow!("This chat no longer exists"))?;
                    ops::organize(p, project, Some(title), None)?
                } else if project.starts_with("opencode:") {
                    ops::oc_rename(p, id, title)?
                } else {
                    ops::claude_rename(p, project, id, title)?
                }
            }
            "/api/visibility" => {
                if !local {
                    bail!("Only Codex and Antigravity chats can be hidden");
                }
                self.chat(project, id).ok_or_else(|| anyhow!("This chat no longer exists"))?;
                ops::organize(p, project, None, Some(b["hidden"] == true))?
            }
            "/api/delete-sessions" => {
                let (mut trash, mut deleted, mut active) = (vec![], vec![], vec![]);
                let mut errors = vec![];
                for it in b["items"].as_array().ok_or_else(|| anyhow!("Nothing selected"))? {
                    match self.delete_chat(string(&it["project"]), string(&it["id"]), b["force"] == true) {
                        Ok(t) => {
                            trash.push(t);
                            deleted.push(it["id"].clone());
                        }
                        Err(e) if e.to_string() == ops::ACTIVE => active.push(it["id"].clone()),
                        Err(e) => errors.push(e.to_string()),
                    }
                }
                if !errors.is_empty() && trash.is_empty() && active.is_empty() {
                    bail!("{}", errors[0]);
                }
                return Ok(json!({"deleted": deleted, "active": active, "trash": trash, "errors": errors}));
            }
            "/api/memory" => return Ok(json!({"content": ops::memory_read(p, project, name)?})),
            "/api/save-memory" => ops::memory_write(p, project, name, string(&b["content"]), b["create"] == true)?,
            "/api/delete-memory" => return Ok(json!({"trash": [ops::memory_delete(p, project, name)?]})),
            "/api/delete-memories" => {
                let mut trash = vec![];
                for it in b["items"].as_array().ok_or_else(|| anyhow!("Nothing selected"))? {
                    let r = if it["rules"] == true {
                        ops::rules_delete(p)
                    } else {
                        ops::memory_delete(p, string(&it["project"]), string(&it["name"]))
                    };
                    match r {
                        Ok(t) => trash.push(t),
                        Err(e) if trash.is_empty() => return Err(e),
                        Err(e) => return Ok(json!({"trash": trash, "error": e.to_string()})),
                    }
                }
                return Ok(json!({"trash": trash}));
            }
            "/api/oc-rules" => return Ok(json!({"content": ops::rules_read(p)})),
            "/api/save-oc-rules" => ops::rules_write(p, string(&b["content"]))?,
            "/api/delete-oc-rules" => return Ok(json!({"trash": [ops::rules_delete(p)?]})),
            "/api/trash/restore" => ops::trash_restore(p, id)?,
            "/api/trash/purge" => ops::trash_purge(p, Some(id).filter(|i| !i.is_empty()))?,
            "/api/update" => {
                return if b["latest"].is_string() {
                    update::install(string(&b["latest"]), string(&b["digest"]))
                } else {
                    update::latest()
                }
            }
            "/api/ping" => (),
            _ => bail!("Unknown action {route}"),
        }
        Ok(json!({"ok": true}))
    }
}

type State = Mutex<Option<App>>;

#[tauri::command]
async fn request(app: tauri::AppHandle, route: String, payload: V) -> Result<V, String> {
    if route == "/smoke-test-ready" {
        if env::args().any(|a| a == "--smoke-test") {
            println!("Rendered: {} rows", payload["rows"]);
            app.exit(0);
        }
        return Ok(V::Null);
    }
    tauri::async_runtime::spawn_blocking(move || -> Result<V> {
        // Update checks talk to the network, so they don't hold up everything else.
        if route == "/api/update" {
            return if payload["latest"].is_string() {
                update::install(string(&payload["latest"]), string(&payload["digest"]))
            } else {
                update::latest()
            };
        }
        let state = app.state::<State>();
        let mut guard = state.lock().map_err(|_| anyhow!("Please reopen the app"))?;
        if guard.is_none() {
            *guard = Some(App::new(Paths::from_env()?));
        }
        guard.as_mut().unwrap().handle(&route, &payload)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.iter().any(|a| a == "--version") {
        return println!("Agent Chat Manager {}", update::VERSION);
    }
    if args.iter().any(|a| a == "--uninstall") {
        return update::uninstall();
    }
    if args.iter().any(|a| a == "--install") {
        return update::ensure_installed();
    }
    if args.iter().any(|a| a == "--summary") {
        let h = History::scan(&Paths::from_env().expect("home folder"));
        let mut counts = BTreeMap::new();
        for p in h.projects.values() {
            for s in p["sessions"].as_array().unwrap() {
                *counts.entry(string(&s["source"]).to_string()).or_insert(0) += 1;
            }
        }
        let memories: usize = h.projects.values().map(|p| p["memories"].as_array().map_or(0, Vec::len)).sum();
        return println!("Chats {counts:?}, memories {memories}, warnings {}", h.warnings.len());
    }
    // Development only: run one request without a window, e.g. --call /api/all '{}'
    #[cfg(debug_assertions)]
    if let Some(i) = args.iter().position(|a| a == "--call") {
        let mut app = App::new(Paths::from_env().expect("home folder"));
        let body: V = serde_json::from_str(args.get(i + 2).map_or("{}", |s| s)).expect("JSON body");
        match app.handle(&args[i + 1], &body) {
            Ok(v) => println!("{v}"),
            Err(e) => println!("ERROR: {e}"),
        }
        return;
    }
    if !args.iter().any(|a| a == "--smoke-test") {
        update::ensure_installed();
    }
    // The desktop matches windows to menu entries (and taskbar pins) by this name.
    glib::set_prgname(Some(update::APP_ID));
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .manage(State::new(None))
        .setup(|_app| {
            // Development only: run a script in the page a moment after it opens, e.g. to try the UI.
            #[cfg(debug_assertions)]
            if let Some(js) = env::args().skip_while(|a| a != "--eval").nth(1) {
                let w = _app.get_webview_window("main").expect("main window");
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(3));
                    let _ = w.eval(&js);
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![request])
        .run(tauri::generate_context!())
        .expect("Starting Agent Chat Manager");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::Path};

    fn app(root: &Path) -> App {
        App::new(Paths::under(root))
    }
    const SID: &str = "00000000-0000-4000-8000-000000000001";

    #[test]
    fn claude_chat_delete_restore_rename() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let proj = root.join(".claude/projects/-tmp-example");
        fs::create_dir_all(proj.join(SID).join("tool-results"))?;
        fs::write(proj.join(SID).join("tool-results/a.txt"), "tool output")?;
        fs::create_dir_all(root.join(".claude/file-history").join(SID))?;
        let transcript = proj.join(format!("{SID}.jsonl"));
        let original = "{\"type\":\"user\",\"entrypoint\":\"cli\",\"cwd\":\"/tmp/example\",\"message\":{\"content\":\"Hello\"}}\n";
        fs::write(&transcript, original)?;
        let mut a = app(root);
        let list = a.handle("/api/all", &json!({}))?;
        assert_eq!(list["projects"][0]["sessions"][0]["source"], "terminal");
        let item = json!({"project":"-tmp-example","id":SID});
        assert_eq!(a.handle("/api/conversation", &item)?["messages"][0]["text"], "Hello");
        // Just written, so it counts as open until forced.
        let r = a.handle("/api/delete-sessions", &json!({"items":[item]}))?;
        assert_eq!(r["active"][0], SID);
        assert!(transcript.exists());
        let r = a.handle("/api/delete-sessions", &json!({"items":[item],"force":true}))?;
        assert!(!transcript.exists() && !proj.join(SID).exists() && !root.join(".claude/file-history").join(SID).exists());
        assert_eq!(a.handle("/api/all", &json!({}))?["trash"][0]["label"], "Hello");
        a.handle("/api/trash/restore", &json!({"id": r["trash"][0]}))?;
        assert_eq!(fs::read_to_string(&transcript)?, original);
        assert_eq!(fs::read_to_string(proj.join(SID).join("tool-results/a.txt"))?, "tool output");
        assert!(ops::trash_list(&a.paths).is_empty());
        a.handle("/api/rename-session", &json!({"project":"-tmp-example","id":SID,"title":"New name"}))?;
        assert_eq!(a.handle("/api/all", &json!({}))?["projects"][0]["sessions"][0]["title"], "New name");
        Ok(())
    }

    #[test]
    fn memories_and_index() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mem = root.join(".claude/projects/-tmp-example/memory");
        fs::create_dir_all(&mem)?;
        let index = "- [One](one.md) — first\n- [Two](two.md) — second\n";
        fs::write(mem.join("MEMORY.md"), index)?;
        fs::write(mem.join("one.md"), "---\nname: one\n---\nfirst")?;
        fs::write(mem.join("two.md"), "---\nname: two\n---\nsecond")?;
        let mut a = app(root);
        a.handle("/api/all", &json!({}))?;
        let p = "-tmp-example";
        assert!(a.handle("/api/memory", &json!({"project":p,"name":"../x.md"})).is_err());
        assert!(a.handle("/api/save-memory", &json!({"project":"..","name":"x.md","content":"x"})).is_err());
        a.handle("/api/save-memory", &json!({"project":p,"name":"one.md","content":"changed"}))?;
        assert_eq!(fs::read_to_string(mem.join("one.md"))?, "changed");
        assert!(a.handle("/api/save-memory", &json!({"project":p,"name":"one.md","content":"x","create":true})).is_err());
        let r = a.handle("/api/delete-memories", &json!({"items":[{"project":p,"name":"one.md"},{"project":p,"name":"two.md"}]}))?;
        assert_eq!(fs::read_to_string(mem.join("MEMORY.md"))?, "");
        assert!(!mem.join("one.md").exists());
        for id in r["trash"].as_array().unwrap().iter().rev() {
            a.handle("/api/trash/restore", &json!({"id":id}))?;
        }
        assert_eq!(fs::read_to_string(mem.join("MEMORY.md"))?, index);
        assert_eq!(fs::read_to_string(mem.join("two.md"))?, "---\nname: two\n---\nsecond");
        Ok(())
    }

    #[test]
    fn opencode_delete_restore() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let p = Paths::under(root);
        fs::create_dir_all(p.oc_db.parent().unwrap())?;
        let db = rusqlite::Connection::open(&p.oc_db)?;
        db.execute_batch(
            "CREATE TABLE project(id,worktree);
             CREATE TABLE session_v2(id PRIMARY KEY,project_id,directory,title,time_created,time_updated,parent_id,time_busy,time_idle);
             CREATE TABLE session_message(session_id,id,type,seq,data,time_created);
             CREATE TABLE session_part(session_id,message_id,type,ordinal,data,blob);
             INSERT INTO session_v2 VALUES('ses_a','p','/example','test',1000,2000,NULL,NULL,NULL);
             INSERT INTO session_v2 VALUES('ses_b','p','/example','helper',1000,2000,'ses_a',NULL,NULL);
             INSERT INTO session_message VALUES('ses_a','m','user',1,'{\"text\":\"sample\"}',1000);
             INSERT INTO session_part VALUES('ses_b','m2','text',0,'{\"text\":\"x\"}',x'00ff10');",
        )?;
        let dump = |db: &rusqlite::Connection| -> Vec<String> {
            ["session_v2", "session_message", "session_part"].iter().map(|t| {
                let mut q = db.prepare(&format!("SELECT quote(rowid)||'|'||* FROM {t}")).unwrap_or_else(|_| db.prepare(&format!("SELECT * FROM {t}")).unwrap());
                let n = q.column_count();
                q.query_map([], |r| Ok((0..n).map(|i| format!("{:?}", r.get_ref(i).unwrap())).collect::<Vec<_>>().join(","))).unwrap()
                    .map(Result::unwrap).collect::<Vec<_>>().join(";")
            }).collect()
        };
        let before = dump(&db);
        let mut a = app(root);
        a.handle("/api/all", &json!({}))?;
        let r = a.handle("/api/delete-sessions", &json!({"items":[{"project":"opencode:p","id":"ses_a"}]}))?;
        assert_eq!(r["deleted"][0], "ses_a");
        assert_eq!(db.query_row("SELECT count(*) FROM session_v2", [], |r| r.get::<_, i64>(0))?, 0);
        a.handle("/api/trash/restore", &json!({"id":r["trash"][0]}))?;
        assert_eq!(dump(&db), before);
        a.handle("/api/rename-session", &json!({"project":"opencode:p","id":"ses_a","title":"Renamed"}))?;
        assert_eq!(db.query_row("SELECT title FROM session_v2 WHERE id='ses_a'", [], |r| r.get::<_, String>(0))?, "Renamed");
        Ok(())
    }

    #[test]
    fn codex_delete_restore() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let p = Paths::under(root);
        let day = p.codex.join("sessions/2026/12/20");
        fs::create_dir_all(&day)?;
        let rollout = day.join(format!("rollout-2026-12-20T10-00-00-{SID}.jsonl"));
        let body = format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{SID}\",\"cwd\":\"/proj\"}}}}\n{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"user_message\",\"message\":\"Hi\"}}}}\n");
        fs::write(&rollout, &body)?;
        let index = format!("{{\"id\":\"other\",\"thread_name\":\"Other\"}}\n{{\"id\":\"{SID}\",\"thread_name\":\"Mine\"}}\n");
        fs::write(p.codex.join("session_index.jsonl"), &index)?;
        let state = rusqlite::Connection::open(p.codex.join("state_5.sqlite"))?;
        state.execute_batch(&format!(
            "CREATE TABLE threads(id PRIMARY KEY, rollout_path, title);
             CREATE TABLE thread_attachments(thread_id REFERENCES threads(id), name);
             INSERT INTO threads VALUES('{SID}','{}','Mine');
             INSERT INTO thread_attachments VALUES('{SID}','file');", rollout.display()))?;
        drop(state);
        let mut a = app(root);
        let list = a.handle("/api/all", &json!({}))?;
        assert_eq!(list["projects"][0]["sessions"][0]["title"], "Mine");
        let item = json!({"project":format!("codex:{SID}"),"id":SID});
        let r = a.handle("/api/delete-sessions", &json!({"items":[item],"force":true}))?;
        assert_eq!(r["deleted"][0], SID, "{r}");
        assert!(!rollout.exists());
        assert_eq!(fs::read_to_string(p.codex.join("session_index.jsonl"))?, "{\"id\":\"other\",\"thread_name\":\"Other\"}\n");
        let state = rusqlite::Connection::open(p.codex.join("state_5.sqlite"))?;
        assert_eq!(state.query_row("SELECT count(*) FROM threads", [], |r| r.get::<_, i64>(0))?, 0);
        a.handle("/api/trash/restore", &json!({"id":r["trash"][0]}))?;
        assert_eq!(fs::read_to_string(&rollout)?, body);
        assert_eq!(fs::read_to_string(p.codex.join("session_index.jsonl"))?, index);
        assert_eq!(state.query_row("SELECT count(*) FROM thread_attachments", [], |r| r.get::<_, i64>(0))?, 1);
        // Codex renames and hides are kept by the manager, not in Codex's files.
        a.handle("/api/rename-session", &json!({"project":format!("codex:{SID}"),"id":SID,"title":"Local name"}))?;
        a.handle("/api/visibility", &json!({"project":format!("codex:{SID}"),"id":SID,"hidden":true}))?;
        let s = &a.handle("/api/all", &json!({}))?["projects"][0]["sessions"][0];
        assert_eq!((s["title"].as_str(), s["hidden"].as_bool()), (Some("Local name"), Some(true)));
        assert_eq!(fs::read_to_string(&rollout)?, body);
        Ok(())
    }

    #[test]
    fn antigravity_is_hide_only() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let log = root.join(".gemini/antigravity-cli/brain/sample/.system_generated/logs");
        fs::create_dir_all(&log)?;
        fs::write(log.join("transcript.jsonl"), r#"{"type":"USER_INPUT","content":"<USER_REQUEST>test</USER_REQUEST>"}"#)?;
        let mut a = app(root);
        let list = a.handle("/api/all", &json!({}))?;
        let s = &list["projects"][0]["sessions"][0];
        assert_eq!(s["title"], "test");
        let item = json!({"project":s["project"],"id":s["id"]});
        assert!(a.handle("/api/delete-sessions", &json!({"items":[item],"force":true})).is_err());
        assert!(log.join("transcript.jsonl").exists());
        Ok(())
    }
}
