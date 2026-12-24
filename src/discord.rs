//! Discord Rich Presence over the local IPC socket (Discord, yapfast, arRPC).
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{collections::VecDeque, path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        unix::{OwnedReadHalf, OwnedWriteHalf},
        UnixStream,
    },
    sync::{mpsc, watch},
    time::{timeout, Instant},
};

const WAIT: Duration = Duration::from_secs(20);

/// Discord takes 5 presence updates per 20 s. Clients queue what is over, so
/// waiting here instead means the line that goes out is the current one.
struct Limiter {
    sent: VecDeque<Instant>,
}

impl Limiter {
    const COUNT: usize = 5;
    const WINDOW: Duration = Duration::from_millis(20_000);

    fn ready_at(&self) -> Instant {
        match self.sent.len().checked_sub(Self::COUNT) {
            Some(i) => self.sent[i] + Self::WINDOW,
            None => Instant::now(),
        }
    }

    fn record(&mut self) {
        self.sent.push_back(Instant::now());
        while self.sent.len() > Self::COUNT {
            self.sent.pop_front();
        }
    }
}

async fn write(out: &mut OwnedWriteHalf, op: u32, body: &[u8]) -> Result<()> {
    let mut frame = Vec::with_capacity(8 + body.len());
    frame.extend_from_slice(&op.to_le_bytes());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(body);
    timeout(WAIT, out.write_all(&frame)).await??;
    Ok(())
}

async fn read(input: &mut OwnedReadHalf) -> Result<(u32, Vec<u8>)> {
    let op = input.read_u32_le().await?;
    let len = input.read_u32_le().await? as usize;
    ensure!(len <= 1 << 20, "oversized frame");
    let mut body = vec![0; len];
    input.read_exact(&mut body).await?;
    Ok((op, body))
}

fn sockets() -> Vec<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/tmp".into());
    let dirs = [
        "",
        "app/com.discordapp.Discord",
        "app/dev.vencord.Vesktop",
        ".flatpak/dev.vencord.Vesktop/xdg-run",
    ];
    dirs.iter()
        .flat_map(|d| (0..10).map(move |i| (d, i)))
        .map(|(d, i)| base.join(d).join(format!("discord-ipc-{i}")))
        .collect()
}

async fn handshake(stream: UnixStream, client_id: &str) -> Result<(OwnedReadHalf, OwnedWriteHalf)> {
    let (mut input, mut output) = stream.into_split();
    write(
        &mut output,
        0,
        &serde_json::to_vec(&json!({"v": 1, "client_id": client_id}))?,
    )
    .await?;
    let (_, body) = timeout(WAIT, read(&mut input)).await??;
    let reply: Value = serde_json::from_slice(&body)?;
    ensure!(reply["evt"] == "READY", "refused: {reply}");
    Ok((input, output))
}

async fn connect(client_id: &str) -> Result<(OwnedReadHalf, OwnedWriteHalf)> {
    let mut last = None;
    for path in sockets() {
        // Sockets left behind by a closed client refuse the connection.
        let Ok(stream) = UnixStream::connect(&path).await else {
            continue;
        };
        match handshake(stream, client_id).await {
            Ok(halves) => {
                eprintln!("discord: connected at {}", path.display());
                return Ok(halves);
            }
            Err(e) => last = Some(e.context(path.display().to_string())),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no Discord client is running")))
}

/// Keeps Discord showing whatever `card` holds. Dropping the connection
/// clears the card, so there is nothing to undo on exit.
pub async fn run(client_id: String, mut card: watch::Receiver<Option<Value>>) {
    let mut limiter = Limiter { sent: VecDeque::new() };
    let mut told = String::new();
    let mut wait = 2;
    loop {
        // Only connect once there is something to show.
        if card.wait_for(Option::is_some).await.is_err() {
            return;
        }
        let since = Instant::now();
        let error = match connect(&client_id).await {
            Ok(halves) => show(halves, &mut card, &mut limiter).await.err(),
            Err(e) => Some(e),
        };
        let Some(error) = error else { return };
        let error = format!("{error:#}");
        if error != told {
            eprintln!("discord: {error}; will keep trying");
            told = error;
        }
        wait = if since.elapsed() > Duration::from_secs(60) {
            2
        } else {
            (wait * 2).min(60)
        };
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
}

async fn show(
    (mut input, mut output): (OwnedReadHalf, OwnedWriteHalf),
    card: &mut watch::Receiver<Option<Value>>,
    limiter: &mut Limiter,
) -> Result<()> {
    // Frames are read in their own task: a half-read frame can't be cancelled.
    let (tx, mut frames) = mpsc::channel(8);
    let reader = tokio::spawn(async move {
        while let Ok(frame) = read(&mut input).await {
            if tx.send(frame).await.is_err() {
                break;
            }
        }
    });
    let mut shown: Option<Value> = None;
    let mut art = Value::Null;
    let mut nonce = 0u64;
    let result = loop {
        let pending = *card.borrow() != shown;
        tokio::select! {
            frame = frames.recv() => match frame {
                None => break Err(anyhow::anyhow!("disconnected")),
                Some((3, body)) => write(&mut output, 4, &body).await?,
                Some((2, body)) => break Err(anyhow::anyhow!("closed: {}", String::from_utf8_lossy(&body))),
                Some((_, body)) => {
                    let reply: Value = serde_json::from_slice(&body).unwrap_or_default();
                    if reply["evt"] == "ERROR" {
                        eprintln!("discord: card refused: {}", reply["data"]["message"]);
                    }
                }
            },
            changed = card.changed() => if changed.is_err() { break Ok(()) },
            _ = tokio::time::sleep_until(limiter.ready_at()), if pending => {
                let next = card.borrow_and_update().clone();
                nonce += 1;
                let message = json!({
                    "cmd": "SET_ACTIVITY", "nonce": nonce.to_string(),
                    "args": {"pid": std::process::id(), "activity": next},
                });
                write(&mut output, 1, &serde_json::to_vec(&message)?).await.context("sending")?;
                limiter.record();
                // yapfast sends a new cover as a second update once Discord has fetched it.
                let cover = next.as_ref().map(|n| n["assets"]["large_image"].clone()).unwrap_or_default();
                if !cover.is_null() && cover != art {
                    limiter.record();
                    art = cover;
                }
                shown = next;
            }
        }
    };
    reader.abort();
    if let Err(e) = &result {
        bail!("{e:#}");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn keeps_to_five_updates_in_twenty_seconds() {
        let mut limiter = Limiter { sent: VecDeque::new() };
        let mut times = Vec::new();
        for _ in 0..23 {
            tokio::time::sleep_until(limiter.ready_at()).await;
            limiter.record();
            times.push(Instant::now());
        }
        assert!(times.windows(6).all(|w| w[5] - w[0] >= Duration::from_secs(20)));
    }
}
