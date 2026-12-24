mod config;
mod discord;
mod lyrics;
mod mpris;

use anyhow::Result;
use config::Config;
use lyrics::Card;
use mpris::{now_ms, Playing, Track};
use serde_json::{json, Value};
use std::{io::Write, time::Duration};
use tokio::sync::{mpsc, watch};

/// How long to hold a new song's first card back for its lyrics, which saves
/// one of Discord's few updates.
const LYRICS_GRACE_MS: i64 = 2500;
/// How often to look whether spotifast has saved Spotify's lyrics meanwhile.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// Skipping songs looks like a short stop; don't clear the card for it.
const STOP_GRACE: Duration = Duration::from_millis(1500);

/// Player clocks wander a little. The progress bar may be this far off before
/// it is worth an update of its own.
const BAR_SLACK_MS: i64 = 1500;
/// After a seek, skip a line that has less than this left.
const TOO_SHORT_MS: i64 = 1000;

const NO_APP: &str = "lyricast needs a Discord application to show cards as. Making one is free:

  1. Open https://discord.com/developers/applications and choose New Application
  2. Copy its Application ID
  3. Put this in ~/.config/lyricast/config.toml:  client_id = \"<the ID>\"";
/// sysexits' EX_CONFIG; the service doesn't restart on it.
const BAD_CONFIG: i32 = 78;

const HELP: &str = "lyricast: shows the current lyric on your Discord profile

  lyricast         run (Ctrl-C stops it and clears the card)
  lyricast now     print the song and its cards, without touching Discord

Settings: ~/.config/lyricast/config.toml (see config.example.toml)";

/// The index of the card on show at `pos`.
fn at(cards: &[Card], pos: i64) -> Option<usize> {
    cards.partition_point(|c| c.at <= pos).checked_sub(1)
}

/// As `at`, but passes over a card that is nearly done and isn't up already.
fn pick(cards: &[Card], pos: i64, shown: Option<usize>) -> Option<usize> {
    let current = at(cards, pos);
    if current != shown {
        let next = current.map_or(0, |i| i + 1);
        if cards.get(next).is_some_and(|c| c.at - pos < TOO_SHORT_MS) {
            return Some(next);
        }
    }
    // An early card stays up until its own time comes.
    match (current, shown) {
        (c, Some(s)) if s == c.map_or(0, |i| i + 1) && cards[s].at - pos < TOO_SHORT_MS => Some(s),
        _ => current,
    }
}

fn activity(config: &Config, playing: &Playing, started_ms: i64, lyric: Option<&[String]>) -> Value {
    let track = &playing.track;
    let artists = track.artists.join(", ");
    // Clients show three rows and cut each off at the edge. With lyrics: the
    // song, then the words. Without: song, artists, album.
    let (state, third) = match lyric {
        Some(rows) => (
            rows.first().cloned().unwrap_or_default(),
            rows.get(1).cloned().unwrap_or_default(),
        ),
        None => (artists, track.album.clone()),
    };
    let details = match track.artists.first().filter(|_| lyric.is_some()) {
        Some(artist) => format!("{} · {artist}", lyrics::clean_title(&track.title)),
        None => track.title.clone(),
    };
    let mut card = json!({
        "type": 2,
        "name": config.name,
        "details": lyrics::clip(&details),
        // 1 shows `state` in member lists, 2 shows `details`.
        "status_display_type": if lyric.is_some() && config.lyric_in_member_list { 1 } else { 2 },
        "timestamps": {"start": started_ms},
    });
    if !state.is_empty() {
        card["state"] = json!(lyrics::clip(&state));
    }
    if track.duration_ms > 0 {
        card["timestamps"]["end"] = json!(started_ms + track.duration_ms);
    }
    if let Some(art) = &track.art {
        card["assets"]["large_image"] = json!(art);
    }
    if !third.is_empty() {
        card["assets"]["large_text"] = json!(lyrics::clip(&third));
    }
    if let Some(url) = &track.url {
        card["details_url"] = json!(url);
        card["buttons"] = json!([{"label": "Listen on Spotify", "url": url}]);
    }
    card
}

async fn run(config: Config) -> Result<()> {
    let (player_tx, mut player) = watch::channel(None);
    let (card_tx, card_rx) = watch::channel(None);
    let (found_tx, mut found) = mpsc::unbounded_channel::<(Track, Vec<Card>)>();
    tokio::spawn(mpris::follow(config.players.clone(), player_tx));
    tokio::spawn(discord::run(config.client_id.clone(), card_rx));

    let mut song: Option<Track> = None;
    let mut cards: Option<Vec<Card>> = None;
    let mut hold_until = 0;
    let mut shown: Option<usize> = None;
    let mut from_spotify = false;
    let mut bar_start = 0;
    loop {
        let playing = player.borrow_and_update().clone();
        let mut sleep = Duration::from_secs(3600);
        match &playing {
            None => {
                if card_tx.borrow().is_some() {
                    if tokio::time::timeout(STOP_GRACE, player.changed()).await.is_ok() {
                        continue;
                    }
                    card_tx.send_replace(None);
                }
            }
            Some(playing) => {
                if !song.as_ref().is_some_and(|s| s.same_song(&playing.track)) {
                    song = Some(playing.track.clone());
                    cards = None;
                    shown = None;
                    bar_start = playing.started_ms;
                    hold_until = now_ms() + LYRICS_GRACE_MS;
                    from_spotify = false;
                    let (track, tx, config) = (playing.track.clone(), found_tx.clone(), config.clone());
                    tokio::task::spawn_blocking(move || {
                        let lrc = lyrics::find(&track).unwrap_or_default();
                        let cards = lyrics::cards(&lyrics::parse(&lrc), config.min_card_ms, config.row_chars);
                        eprintln!("{} — {}: {} cards", track.title, track.artists.join(", "), cards.len());
                        let _ = tx.send((track, cards));
                    });
                }
                if (bar_start - playing.started_ms).abs() > BAR_SLACK_MS {
                    bar_start = playing.started_ms;
                }
                if !from_spotify {
                    if let Some(lines) = lyrics::from_spotify(&playing.track) {
                        from_spotify = true;
                        cards = Some(lyrics::cards(&lines, config.min_card_ms, config.row_chars));
                        shown = None;
                        eprintln!("{}: using Spotify's lyrics", playing.track.title);
                    }
                }
                let held = hold_until - now_ms();
                if cards.is_none() && held > 0 {
                    sleep = Duration::from_millis(held as u64);
                } else {
                    let cards = cards.as_deref().unwrap_or_default();
                    let pos = now_ms() - playing.started_ms + config.offset_ms;
                    shown = pick(cards, pos, shown);
                    let next = cards.get(shown.map_or(0, |i| i + 1)).map(|c| c.at);
                    let intro = [lyrics::INSTRUMENTAL.to_owned()];
                    let lyric = shown
                        .map(|i| cards[i].rows.as_slice())
                        .or((!cards.is_empty()).then_some(&intro[..]));
                    let next_card = Some(activity(&config, playing, bar_start, lyric));
                    card_tx.send_if_modified(|old| {
                        let changed = *old != next_card;
                        *old = next_card;
                        changed
                    });
                    if let Some(next) = next {
                        sleep = Duration::from_millis((next - pos).max(1) as u64);
                    }
                }
            }
        }
        tokio::select! {
            changed = player.changed() => changed?,
            Some((track, new)) = found.recv() => if song.as_ref().is_some_and(|s| s.same_song(&track)) && !from_spotify { cards = Some(new) },
            _ = tokio::time::sleep(if playing.is_some() && !from_spotify { sleep.min(LOOK_AGAIN) } else { sleep }) => {}
        }
    }
}

async fn now(config: Config) -> Result<()> {
    let (tx, mut player) = watch::channel(None);
    tokio::spawn(mpris::follow(config.players.clone(), tx));
    let playing = match tokio::time::timeout(Duration::from_secs(2), player.wait_for(Option::is_some)).await {
        Ok(Ok(p)) => p.clone().unwrap(),
        _ => anyhow::bail!("nothing is playing in: {}", config.players.join(", ")),
    };
    let track = playing.track.clone();
    println!("{} — {}", track.title, track.artists.join(", "));
    let (source, lines) = match lyrics::from_spotify(&track) {
        Some(lines) => ("Spotify", lines),
        None => match tokio::task::spawn_blocking(move || lyrics::find(&track)).await? {
            Some(lrc) => ("LRCLIB", lyrics::parse(&lrc)),
            None => {
                println!("no synced lyrics");
                return Ok(());
            }
        },
    };
    println!("lyrics from {source}");
    let cards = lyrics::cards(&lines, config.min_card_ms, config.row_chars);
    let current = at(&cards, now_ms() - playing.started_ms);
    let mut out = std::io::stdout().lock();
    for (i, card) in cards.iter().enumerate() {
        let mark = if Some(i) == current { '>' } else { ' ' };
        // The reader may leave early, as `head` does.
        if writeln!(
            out,
            "{mark} {}:{:02}  {}",
            card.at / 60_000,
            card.at / 1000 % 60,
            card.rows.join("  |  ")
        )
        .is_err()
        {
            break;
        }
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let arg = std::env::args().nth(1);
    match arg.as_deref() {
        None => {
            let config = config::load().unwrap_or_else(|e| {
                eprintln!("{e:#}");
                std::process::exit(BAD_CONFIG)
            });
            if !config::valid_client_id(&config) {
                eprintln!("{NO_APP}");
                std::process::exit(BAD_CONFIG)
            }
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
            let result = tokio::select! {
                r = run(config) => r,
                _ = tokio::signal::ctrl_c() => Ok(()),
                _ = term.recv() => Ok(()),
            };
            // Don't wait for a lyrics lookup that is still under way.
            if let Err(e) = result {
                eprintln!("{e:#}");
                std::process::exit(1);
            }
            std::process::exit(0)
        }
        Some("now") => now(config::load()?).await,
        Some("-h" | "--help" | "help") => {
            println!("{HELP}");
            Ok(())
        }
        Some(other) => anyhow::bail!("unknown command: {other}\n\n{HELP}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_card_for_a_position_in_either_direction() {
        let cards = [
            Card {
                at: 1000,
                rows: vec!["a".into()],
            },
            Card {
                at: 5000,
                rows: vec!["b".into()],
            },
        ];
        assert_eq!(at(&cards, 0), None);
        assert_eq!(at(&cards, 5000), Some(1));
        assert_eq!(at(&cards, 4999), Some(0));
    }

    #[test]
    fn a_seek_just_before_a_line_change_sends_one_card() {
        let cards = [
            Card {
                at: 1000,
                rows: vec!["a".into()],
            },
            Card {
                at: 5000,
                rows: vec!["b".into()],
            },
        ];
        assert_eq!(pick(&cards, 4500, None), Some(1));
        assert_eq!(pick(&cards, 4600, Some(1)), Some(1));
        assert_eq!(pick(&cards, 5000, Some(1)), Some(1));
        // Playing normally, a line stays up for all of its time.
        assert_eq!(pick(&cards, 4500, Some(0)), Some(0));
        // Seeking back leaves a later card.
        assert_eq!(pick(&cards, 2000, Some(1)), Some(0));
    }
}
