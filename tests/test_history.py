import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from src import claude_manager as app


class HistoryTests(unittest.TestCase):
    def test_local_organization(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            codex = root / ".codex"
            sid = "00000000-0000-4000-8000-000000000001"
            log = codex / "archived_sessions" / f"rollout-{sid}.jsonl"
            log.parent.mkdir(parents=True)
            log.write_text('{"type":"session_meta","payload":{"cwd":"/project"}}\n'
                           '{"type":"event_msg","payload":{"type":"user_message","message":"Hello"}}\n'
                           '{"type":"event_msg","payload":{"type":"agent_message","message":"Hi"}}\n{')
            (codex / "session_index.jsonl").write_text(json.dumps({"id":sid,"thread_name":"Test"}))
            ag = root / ".gemini/antigravity-cli"
            transcript = ag / "brain/one/.system_generated/logs/transcript.jsonl"
            transcript.parent.mkdir(parents=True)
            transcript.write_text('{"type":"USER_INPUT","content":"<USER_REQUEST>Hello</USER_REQUEST>"}\n'
                                  '{"type":"PLANNER_RESPONSE","content":"Hi"}')
            (ag / "conversations").mkdir()
            (ag / "conversations/one.pb").write_bytes(b"binary")
            (ag / "conversations/two.db").write_bytes(b"binary")
            originals = {p:p.read_bytes() for p in root.rglob("*") if p.is_file()}
            with patch.multiple(app, HOME=root, CODEX=codex, TRASH=root/"trash", DATA_DIR=root, PREFS=root/"prefs.sqlite"):
                sessions = [p["sessions"][0] for p in app.local_projects()]
                self.assertEqual(len(sessions), 3)
                self.assertEqual(sessions[0]["title"], "Test")
                for item in sessions:
                    args = item["project"], item["id"]
                    messages = app.read_conversation(*args)
                    if item["detail"] == "Binary only":
                        self.assertEqual(messages[0]["role"], "info")
                    else:
                        self.assertEqual([m["text"] for m in messages], ["Hello", "Hi"])
                    app.rename_session(*args, "New")
                    app.organize(*args, "hidden", True)
                    if item["source"] == "codex":
                        with self.assertRaisesRegex(ValueError, "ACTIVE"):
                            app.delete_session(*args)
                        entry = app.delete_session(*args, force=True)
                        self.assertFalse(log.exists())
                        app.trash_restore(entry)
                    else:
                        with self.assertRaises(ValueError):
                            app.delete_session(*args, force=True)
                for project in app.local_projects():
                    item = project["sessions"][0]
                    self.assertTrue(item["hidden"])
                    self.assertEqual(item["title"], "New")
                    app.organize(item["project"], item["id"], "hidden", False)
                self.assertFalse(any(p["sessions"][0]["hidden"] for p in app.local_projects()))
                self.assertTrue(all(p.read_bytes() == data for p,data in originals.items()))
