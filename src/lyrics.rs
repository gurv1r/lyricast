//! Synced lyrics from LRCLIB, and how they are cut into Discord cards.
use crate::{config, mpris::Track};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::Duration};

/// Unix ms offsets into the song.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub at: i64,
    pub text: String,
}

pub const INSTRUMENTAL: &str = "♪";
/// Discord's limit for a card's text.
const MAX_CHARS: usize = 128;

fn stamp(tag: &str) -> Option<i64> {
    let (min, rest) = tag.split_once(':')?;
    let (sec, frac) = rest.split_once(['.', ':']).unwrap_or((rest, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if min.is_empty() || sec.is_empty() || !digits(min) || !digits(sec) || !digits(frac) {
        return None;
    }
    // ".5", ".53" and ".530" are all fractions of a second.
    let ms: i64 = format!("{frac:0<3}")[..3].parse().ok()?;
    Some(min.parse::<i64>().ok()? * 60_000 + sec.parse::<i64>().ok()? * 1000 + ms)
}

pub fn parse(lrc: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut offset = 0;
    for raw in lrc.lines() {
        let mut rest = raw.trim();
        let mut stamps = Vec::new();
        // A repeated line may carry several stamps: [00:10.00][01:10.00]text
        while let Some((tag, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            if let Some(at) = stamp(tag) {
                stamps.push(at);
            } else if let Some(ms) = tag.strip_prefix("offset:") {
                offset = ms.trim().parse().unwrap_or(0);
            } else {
                break;
            }
            rest = after.trim_start();
        }
        // Drop word timings: <00:10.20>
        let mut text = String::new();
        let mut tail = rest;
        while let Some((before, after)) = tail.split_once('<') {
            text.push_str(before);
            match after.split_once('>') {
                Some((tag, after)) if stamp(tag).is_some() => tail = after,
                _ => {
                    text.push('<');
                    tail = after;
                }
            }
        }
        text.push_str(tail);
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        lines.extend(stamps.into_iter().map(|at| Line { at, text: text.clone() }));
    }
    for line in &mut lines {
        line.at = (line.at - offset).max(0);
    }
    lines.sort_by_key(|l| l.at);
    lines
}

/// What one update shows: one or two rows of words.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub at: i64,
    pub rows: Vec<String>,
}

/// Drops sung asides, "(yeah, yeah)", unless the line is nothing else.
fn without_asides(text: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in text.chars() {
        match c {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    let out = out
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace(" ,", ",")
        .replace(" .", ".");
    let out = out
        .trim_start_matches([',', ' '])
        .trim_end_matches([',', ' '])
        .to_owned();
    if out.chars().any(char::is_alphanumeric) {
        out
    } else {
        text.to_owned()
    }
}

/// A line this much too long stays on one row, rather than leave its last
/// word alone on the next.
const SLACK: usize = 4;

/// Breaks at spaces into rows of `width`; a longer word is cut.
fn wrap(text: &str, width: usize) -> Vec<String> {
    if text.chars().count() <= width + SLACK {
        return vec![text.to_owned()];
    }
    let mut rows: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        let chars: Vec<char> = word.chars().collect();
        for (i, piece) in chars.chunks(width).enumerate() {
            let piece: String = piece.iter().collect();
            match rows.last_mut() {
                Some(row) if i == 0 && row.chars().count() + 1 + piece.chars().count() <= width => {
                    row.push(' ');
                    row.push_str(&piece);
                }
                _ => rows.push(piece),
            }
        }
    }
    rows
}

/// Roughly how long a sung character lasts, at the slowest.
const CHAR_MS: i64 = 110;
/// How late a row may show before it is left out to catch up.
const LATE_MS: i64 = 1500;

/// Cuts lines into rows, each timed by where it falls in its line. A blank
/// row marks where the singing stops.
fn rows(lines: &[Line], width: usize) -> Vec<Line> {
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if line.text.chars().all(|c| "♪♫ ".contains(c)) {
            out.push(Line {
                at: line.at,
                text: String::new(),
            });
            continue;
        }
        let words = wrap(&without_asides(&line.text), width);
        let total = words.iter().map(|w| w.chars().count() as i64).sum::<i64>().max(1);
        let until = lines.get(i + 1).map_or(i64::MAX, |next| next.at - line.at);
        let sung = until.min(total * CHAR_MS);
        let mut before = 0;
        for text in words {
            let at = line.at + sung * before / total;
            before += text.chars().count() as i64;
            out.push(Line { at, text });
        }
    }
    out
}

/// Pairs rows into cards that each last `min_ms`, so Discord's update limit
/// never makes the lyrics fall behind. Rows there is no time for are left out.
pub fn cards(lines: &[Line], min_ms: i64, width: usize) -> Vec<Card> {
    let rows = rows(lines, width.max(8));
    let mut out: Vec<Card> = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        let at = out.last().map_or(rows[i].at, |last| rows[i].at.max(last.at + min_ms));
        // Already over by the time it could show.
        if rows.get(i + 1).is_some_and(|next| next.at + LATE_MS <= at) {
            i += 1;
            continue;
        }
        if rows[i].text.is_empty() {
            // Only a real break is worth a card; a breath leaves the words up.
            let long = rows.get(i + 1).is_none_or(|next| next.at - at >= min_ms);
            if long && out.last().is_none_or(|last| last.rows != [INSTRUMENTAL]) {
                out.push(Card {
                    at,
                    rows: vec![INSTRUMENTAL.into()],
                });
            }
            i += 1;
            continue;
        }
        let mut card = Card {
            at,
            rows: vec![rows[i].text.clone()],
        };
        i += 1;
        if let Some(next) = rows.get(i).filter(|r| !r.text.is_empty() && r.at < at + min_ms) {
            card.rows.push(next.text.clone());
            i += 1;
        }
        out.push(card);
    }
    out
}

fn truncate(text: &str) -> String {
    if text.chars().count() > MAX_CHARS {
        text.chars().take(MAX_CHARS - 1).chain(['…']).collect()
    } else {
        text.to_owned()
    }
}

/// Discord wants 2 to 128 characters; a blank braille cell pads the short.
pub fn clip(text: &str) -> String {
    let mut s = truncate(text);
    if s.chars().count() < 2 {
        s.push('\u{2800}');
    }
    s
}

// ---- Finding them ----

#[derive(Deserialize)]
struct SpotifastAnswer {
    found: Option<SpotifastLyrics>,
}

#[derive(Deserialize)]
struct SpotifastLyrics {
    lines: Vec<SpotifastLine>,
    #[serde(default)]
    synced: bool,
}

#[derive(Deserialize)]
struct SpotifastLine {
    at_ms: Option<i64>,
    text: String,
}

fn parse_spotifast(json: &[u8]) -> Option<Vec<Line>> {
    let found = serde_json::from_slice::<SpotifastAnswer>(json)
        .ok()?
        .found
        .filter(|f| f.synced)?;
    let lines: Vec<Line> = found
        .lines
        .into_iter()
        .filter_map(|l| {
            Some(Line {
                at: l.at_ms?,
                text: l.text.trim().to_owned(),
            })
        })
        .collect();
    (!lines.is_empty()).then_some(lines)
}

/// Spotify's own lyrics, which follow the recording and are better checked
/// than LRCLIB's. Spotifast saves them once its lyrics panel has shown the song.
pub fn from_spotify(track: &Track) -> Option<Vec<Line>> {
    let id = track.url.as_deref()?.rsplit('/').next()?;
    let path = config::cache_home()
        .join("spotifast/lyrics")
        .join(format!("spotify-v2-{id}.json"));
    parse_spotifast(&std::fs::read(path).ok()?)
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Hit {
    track_name: String,
    artist_name: String,
    duration: Option<f64>,
    synced_lyrics: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Cached {
    lrc: Option<String>,
    saved_ms: i64,
}

const MISS_KEPT_MS: i64 = 24 * 3600 * 1000;

fn cache_path(track: &Track) -> PathBuf {
    // FNV-1a: stable between builds, unlike std's hasher.
    let key = format!(
        "{}\0{}\0{}\0{}",
        track.title,
        track.artists.join("\0"),
        track.album,
        track.duration_ms / 1000
    );
    let hash = key
        .bytes()
        .fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    config::cache_dir().join(format!("{hash:016x}.json"))
}

/// Drops what services write differently: "(feat. X)", "- 2011 Remaster".
pub fn clean_title(title: &str) -> String {
    const NOISE: [&str; 11] = [
        "feat",
        "ft.",
        "with ",
        "remaster",
        "radio edit",
        "single version",
        "album version",
        "mono",
        "stereo",
        "from ",
        "bonus track",
    ];
    let noisy = |s: &str| {
        let s = s.to_lowercase();
        NOISE.iter().any(|n| s.contains(n))
    };
    let mut out = title.to_owned();
    for (open, close) in [('(', ')'), ('[', ']')] {
        let mut from = 0;
        while let Some(a) = out[from..].find(open).map(|i| i + from) {
            let Some(b) = out[a..].find(close).map(|i| i + a) else {
                break;
            };
            if noisy(&out[a + 1..b]) {
                out.replace_range(a..=b, "");
            } else {
                from = b;
            }
        }
    }
    if let Some((head, tail)) = out.rsplit_once(" - ") {
        if noisy(tail) {
            out = head.to_owned();
        }
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.is_empty() {
        title.to_owned()
    } else {
        out
    }
}

fn plain(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

fn best(hits: Vec<Hit>, track: &Track) -> Option<String> {
    let title = plain(&clean_title(&track.title));
    let artists: Vec<String> = track
        .artists
        .iter()
        .map(|a| plain(a))
        .filter(|a| !a.is_empty())
        .collect();
    hits.into_iter()
        .filter_map(|hit| {
            let lrc = hit.synced_lyrics.filter(|l| !l.trim().is_empty())?;
            if plain(&clean_title(&hit.track_name)) != title {
                return None;
            }
            let by = plain(&hit.artist_name);
            if !artists.is_empty()
                && !artists
                    .iter()
                    .any(|a| by.contains(a.as_str()) || (!by.is_empty() && a.contains(&by)))
            {
                return None;
            }
            // Another cut of the song has other timings.
            let off = match hit.duration {
                Some(d) if track.duration_ms > 0 => ((d * 1000.0) as i64 - track.duration_ms).abs(),
                _ => 3000,
            };
            (off <= 3000).then_some((off, lrc))
        })
        .min_by_key(|(off, _)| *off)
        .map(|(_, lrc)| lrc)
}

fn ask(agent: &ureq::Agent, path: &str, query: &[(&str, &str)]) -> Result<Option<serde_json::Value>, ureq::Error> {
    let mut res = agent
        .get(format!("https://lrclib.net/api/{path}"))
        .query_pairs(query.iter().copied())
        .header("User-Agent", concat!("lyricast/", env!("CARGO_PKG_VERSION")))
        .call()?;
    match res.status().as_u16() {
        200 => Ok(Some(res.body_mut().read_json()?)),
        404 | 400 => Ok(None),
        code => Err(ureq::Error::StatusCode(code)),
    }
}

fn look_up(track: &Track) -> Result<Option<String>, ureq::Error> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(12)))
        .http_status_as_error(false)
        .build()
        .into();
    let title = clean_title(&track.title);
    let artist = track.artists.first().map(String::as_str).unwrap_or_default();
    let secs = ((track.duration_ms + 500) / 1000).to_string();
    let mut exact = vec![
        ("track_name", track.title.as_str()),
        ("artist_name", artist),
        ("album_name", &track.album),
    ];
    if track.duration_ms > 0 {
        exact.push(("duration", &secs));
    }
    if let Some(hit) = ask(&agent, "get", &exact)? {
        if let Some(lrc) = serde_json::from_value::<Hit>(hit)
            .ok()
            .and_then(|h| h.synced_lyrics)
            .filter(|l| !l.is_empty())
        {
            return Ok(Some(lrc));
        }
    }
    let loose = format!("{title} {artist}");
    let searches: [&[(&str, &str)]; 2] = [&[("track_name", &title), ("artist_name", artist)], &[("q", &loose)]];
    for query in searches {
        let hits = ask(&agent, "search", query)?
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        if let Some(lrc) = best(hits, track) {
            return Ok(Some(lrc));
        }
    }
    Ok(None)
}

/// Blocking. `None` when the song has no synced lyrics or they can't be had.
pub fn find(track: &Track) -> Option<String> {
    let path = cache_path(track);
    let now = crate::mpris::now_ms();
    let cached = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Cached>(&b).ok());
    if let Some(c) = cached.filter(|c| c.lrc.is_some() || now - c.saved_ms < MISS_KEPT_MS) {
        return c.lrc;
    }
    for wait in [2, 8, 0] {
        match look_up(track) {
            Ok(lrc) => {
                let entry = Cached { lrc, saved_ms: now };
                let _ = std::fs::create_dir_all(config::cache_dir());
                if let Err(e) = std::fs::write(&path, serde_json::to_vec(&entry).unwrap_or_default()) {
                    eprintln!("cache: {e}");
                }
                return entry.lrc;
            }
            // Not cached: the next play asks again.
            Err(e) => eprintln!("lrclib: {e}"),
        }
        std::thread::sleep(Duration::from_secs(wait));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(at: i64, text: &str) -> Line {
        Line { at, text: text.into() }
    }

    #[test]
    fn parses_the_lrc_variants() {
        let got = parse(
            "[ar:Someone]\n[00:10.5]a\n[00:12.53][01:12.530]b\r\n[00:14]<00:14.10>c <00:14.50>d <3\n[00:20.00]\n",
        );
        assert_eq!(
            got,
            [
                line(10500, "a"),
                line(12530, "b"),
                line(14000, "c d <3"),
                line(20000, ""),
                line(72530, "b")
            ]
        );
        assert_eq!(parse("[offset:+500]\n[00:01.00]x"), [line(500, "x")]);
    }

    fn card(at: i64, rows: &[&str]) -> Card {
        Card {
            at,
            rows: rows.iter().map(|r| r.to_string()).collect(),
        }
    }

    #[test]
    fn fast_lines_share_a_card() {
        let lines = [
            line(0, "a"),
            line(2000, "b"),
            line(4000, "c"),
            line(6000, "d"),
            line(9000, ""),
            line(20000, "e"),
        ];
        assert_eq!(
            cards(&lines, 4000, 32),
            [
                card(0, &["a", "b"]),
                card(4000, &["c", "d"]),
                card(9000, &["♪"]),
                card(20000, &["e"])
            ]
        );
    }

    #[test]
    fn short_breaths_do_not_blank_the_card() {
        let lines = [line(0, "one"), line(2000, ""), line(5000, ""), line(6000, "two")];
        assert_eq!(cards(&lines, 4000, 32), [card(0, &["one"]), card(6000, &["two"])]);
    }

    #[test]
    fn a_long_line_carries_on_into_the_next_card() {
        let text = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen";
        let got = cards(&[line(0, text), line(8000, "next")], 4000, 32);
        let shown: Vec<&str> = got.iter().flat_map(|c| &c.rows).map(String::as_str).collect();
        assert_eq!(shown.join(" "), format!("{text} next"));
        assert!(got[1].at >= 4000 && got[1].at < 8000);
    }

    #[test]
    fn very_fast_words_never_lag_or_overflow() {
        let lines: Vec<Line> = (0..100)
            .map(|i| line(i * 700, &format!("line number {i} with quite a few words in it")))
            .collect();
        let got = cards(&lines, 4000, 32);
        assert!(got.windows(2).all(|w| w[1].at - w[0].at >= 4000));
        for c in &got {
            assert!(c.rows.len() <= 2 && c.rows.iter().all(|r| r.chars().count() <= 32 + SLACK));
        }
        // What is on show belongs to about now. The last words may come late,
        // as nothing is waiting behind them.
        let rows = rows(&lines, 32);
        let late: Vec<usize> = (0..got.len())
            .filter(|&i| {
                !rows
                    .iter()
                    .any(|r| r.text == got[i].rows[0] && (got[i].at - r.at).abs() <= LATE_MS + 700)
            })
            .collect();
        assert!(late.iter().all(|&i| i == got.len() - 1), "{late:?} of {}", got.len());
    }

    #[test]
    fn asides_go_without_a_trace() {
        assert_eq!(
            without_asides("Paint it blue (blue), then again (ooh)"),
            "Paint it blue, then again"
        );
        assert_eq!(without_asides("(ooh)"), "(ooh)");
        assert_eq!(wrap(&"é".repeat(70), 32).len(), 3);
    }

    #[test]
    fn a_line_slightly_too_long_keeps_its_last_word() {
        assert_eq!(
            wrap("Leave the porch light on for the cat", 32),
            ["Leave the porch light on for the cat"]
        );
    }

    #[test]
    fn reads_spotifasts_answers() {
        let found = br#"{"version":2,"found":{"lines":[{"at_ms":500,"text":" a "},{"at_ms":900,"text":""}],"synced":true,"instrumental":false}}"#;
        assert_eq!(parse_spotifast(found), Some(vec![line(500, "a"), line(900, "")]));
        for none in [
            &br#"{"found":null}"#[..],
            br#"{"found":{"lines":[{"at_ms":null,"text":"a"}],"synced":false}}"#,
            b"{",
        ] {
            assert_eq!(parse_spotifast(none), None);
        }
    }

    #[test]
    fn titles_lose_only_noise() {
        assert_eq!(clean_title("Kettle Song (feat. Ann, Bob)"), "Kettle Song");
        assert_eq!(clean_title("Harbour - 2017 Remaster"), "Harbour");
        assert_eq!(clean_title("Song (Live) [with Bob]"), "Song (Live)");
        assert_eq!(clean_title("Half - Light"), "Half - Light");
        assert_eq!(clean_title("(feat. X)"), "(feat. X)");
    }

    #[test]
    fn picks_the_same_recording() {
        let hit = |name: &str, by: &str, d: f64, l: &str| Hit {
            track_name: name.into(),
            artist_name: by.into(),
            duration: Some(d),
            synced_lyrics: Some(l.into()),
        };
        let track = Track {
            title: "Kettle Song".into(),
            artists: vec!["Ann".into(), "Bob".into()],
            duration_ms: 222_000,
            ..Default::default()
        };
        let hits = vec![
            hit("Kettle Song", "Ann", 260.0, "other cut"),
            hit("Kettle Song", "Somebody", 222.0, "other artist"),
            hit("Kettle Song Live", "Ann", 222.0, "other song"),
            hit("Kettle Song (feat. Bob)", "Ann", 222.0, "right"),
        ];
        assert_eq!(best(hits, &track).as_deref(), Some("right"));
    }
}
