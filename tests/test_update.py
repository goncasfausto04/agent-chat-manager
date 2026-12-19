import hashlib
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from src import claude_manager as app


class UpdateTests(unittest.TestCase):
    def test_release(self):
        data = b'#!/usr/bin/env python3\nVERSION = "9.10.0"\n'
        digest = "sha256:" + hashlib.sha256(data).hexdigest()
        release = json.dumps(dict(tag_name="v9.10.0", assets=[dict(name=app.ASSET, digest=digest)])).encode()
        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp) / app.ASSET
            target.write_bytes(b"old")
            with patch.multiple(app, __file__=str(target), EMBEDDED_PAGE="test"), patch.object(app, "self_path", return_value=target):
                with patch.object(app, "github_bytes", side_effect=[release,b"invalid"]):
                    with self.assertRaisesRegex(ValueError, "Checksum"):
                        app.install_update("v9.10.0", digest)
                self.assertEqual(target.read_bytes(), b"old")
                with patch.object(app, "github_bytes", side_effect=[release,data]):
                    app.install_update("v9.10.0", digest)
                self.assertEqual(target.read_bytes(), data)
                self.assertTrue(target.stat().st_mode & 0o100)
                self.assertEqual(target.with_suffix(".previous").read_bytes(), b"old")

    def test_no_downgrade(self):
        with patch.object(app, "github_bytes", return_value=b'{"tag_name":"v1.1.0"}'):
            self.assertFalse(app.latest_release()["available"])
        self.assertGreater(app.version_key("v1.10.0"), app.version_key("v1.9.9"))
