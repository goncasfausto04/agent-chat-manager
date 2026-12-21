#!/bin/sh
# Build the app and install it to ~/Applications, with a menu entry.
set -eu
cd "$(dirname "$0")/src-tauri"
cargo build --release --locked
mkdir -p "$HOME/Applications"
dest="$HOME/Applications/agent-chat-manager"
install -m 755 target/release/agent-chat-manager "$dest.new"
mv "$dest.new" "$dest"
"$dest" --install
echo "Installed $dest"
