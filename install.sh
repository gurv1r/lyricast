#!/bin/sh
# Builds lyricast, installs it for this user and starts it now and at login.
set -eu
cd "$(dirname "$0")"
cargo build --release --target-dir target/rel
install -Dm755 target/rel/release/lyricast "$HOME/.local/bin/lyricast"
install -Dm644 lyricast.service "$HOME/.config/systemd/user/lyricast.service"
config="${XDG_CONFIG_HOME:-$HOME/.config}/lyricast/config.toml"
[ -e "$config" ] || install -Dm644 config.example.toml "$config"
systemctl --user daemon-reload
systemctl --user enable lyricast
if grep -q '^client_id = ""' "$config"; then
    echo "Almost there: put your Discord application's ID in $config, then run"
    echo "  systemctl --user restart lyricast"
    exit
fi
systemctl --user restart lyricast
