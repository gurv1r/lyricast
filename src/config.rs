use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::PathBuf;

/// ~/.config/lyricast/config.toml. Only `client_id` is needed.
#[derive(Deserialize, Debug, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Discord application the card is sent as. The only key without a default.
    pub client_id: String,
    /// The card's heading: "Listening to <name>".
    pub name: String,
    /// Players to follow, best first. Matched against the MPRIS bus name.
    pub players: Vec<String>,
    /// Show lines this much early, to cover the trip through Discord.
    pub offset_ms: i64,
    /// Shortest time one card stays up. Discord allows 5 updates per 20 s, so
    /// anything under 4 s falls behind on fast songs.
    pub min_card_ms: i64,
    /// Show the lyric, rather than the song, under your name in member lists.
    pub lyric_in_member_list: bool,
    /// Characters that fit in one row of the card.
    pub row_chars: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            client_id: String::new(),
            name: "Spotify".into(),
            players: vec!["spotifast".into(), "spotify".into()],
            offset_ms: 400,
            min_card_ms: 4000,
            lyric_in_member_list: true,
            row_chars: 32,
        }
    }
}

/// Discord ids are plain numbers.
pub fn valid_client_id(config: &Config) -> bool {
    config.client_id.parse::<u64>().is_ok_and(|id| id > 0)
}

fn home(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(fallback))
}

pub fn cache_home() -> PathBuf {
    home("XDG_CACHE_HOME", ".cache")
}

pub fn cache_dir() -> PathBuf {
    cache_home().join("lyricast")
}

pub fn load() -> Result<Config> {
    let path = home("XDG_CONFIG_HOME", ".config").join("lyricast/config.toml");
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("in {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}
