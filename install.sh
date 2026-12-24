#!/bin/sh
# Installs lyricast for this user and starts it now and at every login. Uses the
# program beside this script, as in a release download, or else builds it.
set -eu
cd "$(dirname "$0")"
if [ -f lyricast ]; then
    program=lyricast
else
    cargo build --release --locked --target-dir target/rel
    program=target/rel/release/lyricast
fi
install -Dm755 "$program" "$HOME/.local/bin/lyricast"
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
