#!/bin/sh
set -eu
cd "$(dirname "$0")"
cargo build --locked
name=agent-chat-manager-preview
data="${XDG_DATA_HOME:-$HOME/.local/share}"
apps="$data/applications"
icons="$data/icons/hicolor/scalable/apps"
mkdir -p "$HOME/Applications" "$apps" "$icons"
install -m 755 "target/debug/$name" "$HOME/Applications/$name.new"
mv "$HOME/Applications/$name.new" "$HOME/Applications/$name"
install -m 644 icons/icon.svg "$icons/local.AgentChatManagerPreview.svg"
cat > "$apps/local.AgentChatManagerPreview.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Agent Chat Manager (Rust Preview)
Comment=Try changes in memory without modifying your chat files
Exec="$HOME/Applications/$name"
Icon=local.AgentChatManagerPreview
Terminal=false
Categories=Utility;
EOF
if command -v update-desktop-database >/dev/null; then update-desktop-database "$apps"; fi
