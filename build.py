#!/usr/bin/env python3
"""Bundle src/claude_manager.py + src/index.html into one executable file.

    python3 build.py              -> dist/agent-chat-manager
    python3 build.py --install    -> ~/Applications/agent-chat-manager (then just open it once)
    python3 build.py OUTPUT_PATH  -> anywhere you like
"""
import os
import re
import sys
from pathlib import Path

here = Path(__file__).resolve().parent
args = [a for a in sys.argv[1:] if not a.startswith("--")]
if "--install" in sys.argv:
    out = Path.home() / "Applications" / "agent-chat-manager"
elif args:
    out = Path(args[0]).expanduser()
else:
    out = here / "dist" / "agent-chat-manager"

src = (here / "src" / "claude_manager.py").read_text(encoding="utf-8")
if tag := os.getenv("GITHUB_REF_NAME") if os.getenv("GITHUB_REF_TYPE") == "tag" else None:
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
        raise SystemExit("Release tags must look like v1.2.0")
    src, count = re.subn(r'^VERSION = ".*"$', f'VERSION = "{tag[1:]}"', src, flags=re.M)
    assert count == 1
page = (here / "src" / "index.html").read_text(encoding="utf-8")
marker = "EMBEDDED_PAGE = None"
assert src.count(marker) == 1, "embed marker not found"
bundle = src.replace(marker, "EMBEDDED_PAGE = " + repr(page), 1)

out.parent.mkdir(parents=True, exist_ok=True)
tmp = out.with_name(out.name + ".tmp")
tmp.write_text(bundle, encoding="utf-8")
os.chmod(tmp, 0o755)
tmp.replace(out)
print(f"Built {out} ({out.stat().st_size // 1024} KB)")
