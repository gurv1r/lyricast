//! Follows a player over MPRIS. Signals wake it; nothing is polled except a
//! slow resync that corrects drift.
use anyhow::Result;
use futures_util::StreamExt;
use std::{
    collections::HashMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;
use zbus::{zvariant::OwnedValue, Connection, MatchRule, MessageStream};

const PREFIX: &str = "org.mpris.MediaPlayer2.";
const PATH: &str = "/org/mpris/MediaPlayer2";
const RESYNC: Duration = Duration::from_secs(10);
/// Smaller position changes are jitter, not seeks.
const JITTER_MS: i64 = 250;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Track {
    pub title: String,
    pub artists: Vec<String>,
    pub album: String,
    pub duration_ms: i64,
    pub art: Option<String>,
    pub url: Option<String>,
}

impl Track {
    /// The same song, though the player may since have corrected its details:
    /// Spotify first gives a rounded length, then the real one.
    pub fn same_song(&self, other: &Track) -> bool {
        self.title == other.title && self.artists == other.artists && self.album == other.album && self.url == other.url
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Playing {
    pub track: Track,
    /// Unix time at which the song was, or would have been, at 0:00.
    pub started_ms: i64,
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn text(v: &OwnedValue) -> Option<String> {
    v.downcast_ref::<String>().ok().or_else(|| {
        v.downcast_ref::<zbus::zvariant::ObjectPath>()
            .ok()
            .map(|p| p.to_string())
    })
}

fn int(v: &OwnedValue) -> Option<i64> {
    v.downcast_ref::<i64>()
        .ok()
        .or_else(|| v.downcast_ref::<u64>().ok().map(|n| n as i64))
}

fn list(v: &OwnedValue) -> Vec<String> {
    v.try_clone()
        .ok()
        .and_then(|v| Vec::<String>::try_from(v).ok())
        .unwrap_or_default()
}

/// A link to the song itself, from `xesam:url` or the track id. Spotifast
/// hex-encodes the Spotify URI into the id: `/spotifast/Track/t<hex>`.
fn spotify_url(xesam: Option<String>, trackid: Option<String>) -> Option<String> {
    if let Some(url) = xesam.filter(|u| u.starts_with("https://open.spotify.com/")) {
        return Some(url);
    }
    let last = trackid?.rsplit('/').next()?.to_owned();
    let id = match last.strip_prefix('t').filter(|h| h.len() > 22 && h.len() % 2 == 0) {
        Some(hex) => {
            let bytes: Option<Vec<u8>> = hex
                .as_bytes()
                .chunks(2)
                .map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok())
                .collect();
            String::from_utf8(bytes?)
                .ok()?
                .strip_prefix("spotify:track:")?
                .to_owned()
        }
        None => last,
    };
    (id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then(|| format!("https://open.spotify.com/track/{id}"))
}

async fn read(conn: &Connection, players: &[String]) -> Result<Option<Playing>> {
    let names = zbus::fdo::DBusProxy::new(conn).await?.list_names().await?;
    for wanted in players {
        let wanted = wanted.to_lowercase();
        for name in names.iter().map(|n| n.as_str()) {
            let Some(player) = name.strip_prefix(PREFIX) else {
                continue;
            };
            if !player.to_lowercase().contains(&wanted) {
                continue;
            }
            // A player that quits or misbehaves midway is simply not playing.
            if let Ok(Some(playing)) = read_player(conn, name).await {
                return Ok(Some(playing));
            }
        }
    }
    Ok(None)
}

async fn read_player(conn: &Connection, name: &str) -> Result<Option<Playing>> {
    let props = zbus::fdo::PropertiesProxy::builder(conn)
        .destination(name.to_owned())?
        .path(PATH)?
        .build()
        .await?;
    let iface = zbus::names::InterfaceName::try_from("org.mpris.MediaPlayer2.Player")?;
    let status = props.get(iface.clone(), "PlaybackStatus").await?;
    if text(&status).as_deref() != Some("Playing") {
        return Ok(None);
    }
    let meta: HashMap<String, OwnedValue> = props.get(iface.clone(), "Metadata").await?.try_into()?;
    // Read last, right before the clock, so the two agree.
    let position = int(&props.get(iface, "Position").await?).unwrap_or(0) / 1000;
    let started_ms = now_ms() - position;
    let string = |key: &str| meta.get(key).and_then(text).filter(|s| !s.trim().is_empty());
    let Some(title) = string("xesam:title") else {
        return Ok(None);
    };
    Ok(Some(Playing {
        track: Track {
            title,
            artists: meta.get("xesam:artist").map(list).unwrap_or_default(),
            album: string("xesam:album").unwrap_or_default(),
            duration_ms: meta.get("mpris:length").and_then(int).unwrap_or(0) / 1000,
            art: string("mpris:artUrl").filter(|u| u.starts_with("https://")),
            url: spotify_url(string("xesam:url"), string("mpris:trackid")),
        },
        started_ms,
    }))
}

pub async fn follow(players: Vec<String>, tx: watch::Sender<Option<Playing>>) {
    loop {
        if let Err(e) = session(&players, &tx).await {
            eprintln!("mpris: {e:#}; retrying");
        }
        tx.send_replace(None);
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn session(players: &[String], tx: &watch::Sender<Option<Playing>>) -> Result<()> {
    let conn = Connection::session().await?;
    let signals = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .path(PATH)?
        .build();
    let owners = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .arg0ns("org.mpris.MediaPlayer2")?
        .build();
    let mut signals = MessageStream::for_match_rule(signals, &conn, Some(64)).await?;
    let mut owners = MessageStream::for_match_rule(owners, &conn, Some(64)).await?;
    loop {
        let next = read(&conn, players).await?;
        tx.send_if_modified(|old| {
            if let (Some(a), Some(b)) = (old.as_ref(), next.as_ref()) {
                if a.track == b.track && (a.started_ms - b.started_ms).abs() < JITTER_MS {
                    return false;
                }
            }
            let changed = *old != next;
            *old = next;
            changed
        });
        let woke = tokio::select! {
            m = signals.next() => m.is_some(),
            m = owners.next() => m.is_some(),
            _ = tokio::time::sleep(RESYNC) => true,
        };
        anyhow::ensure!(woke, "session bus closed");
        // Players send several signals per change; let them settle.
        tokio::time::sleep(Duration::from_millis(60)).await;
        while let Some(Some(_)) = futures_util::FutureExt::now_or_never(signals.next()) {}
        while let Some(Some(_)) = futures_util::FutureExt::now_or_never(owners.next()) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_corrected_length_is_the_same_song() {
        let first = Track {
            title: "Kettle Song".into(),
            duration_ms: 234_000,
            ..Default::default()
        };
        assert!(first.same_song(&Track {
            duration_ms: 233_529,
            ..first.clone()
        }));
        assert!(!first.same_song(&Track {
            title: "Harbour".into(),
            ..first.clone()
        }));
    }

    #[test]
    fn links_to_the_song() {
        let want = Some("https://open.spotify.com/track/2IC9jr5cG0XE7BXxtX8m5".to_owned() + "x");
        let hex: String = "spotify:track:2IC9jr5cG0XE7BXxtX8m5x"
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(spotify_url(None, Some(format!("/spotifast/Track/t{hex}"))), want);
        assert_eq!(
            spotify_url(None, Some("/com/spotify/track/2IC9jr5cG0XE7BXxtX8m5x".into())),
            want
        );
        assert_eq!(
            spotify_url(None, Some("/org/mpris/MediaPlayer2/TrackList/NoTrack".into())),
            None
        );
    }
}
