//! Gamepad transport benchmark: two in-process WebRTC peers joined through a
//! lossy UDP proxy, measuring how long a new controller state takes to arrive.
//!
//! Usage: pd-dc-latency [loss_percent] [one_way_delay_ms] [states]
//!
//! Compares the current path (ordered, reliable channel) with the proposed one
//! (unordered, no retransmits, latest state repeated every 50 ms).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bytes::BytesMut;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use webrtc::data_channel::{DataChannel, DataChannelEvent, RTCDataChannelInit};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCConfigurationBuilder,
    RTCIceGatheringState, RTCSessionDescription,
};

const A_PORT: u16 = 50601;
const B_PORT: u16 = 50602;
const P_FOR_A: u16 = 50611; // A talks to this, it stands in for B
const P_FOR_B: u16 = 50612; // B talks to this, it stands in for A
const STATE_EVERY: Duration = Duration::from_millis(100);
const REPEAT_EVERY: Duration = Duration::from_millis(50);

struct Handler {
    gather: mpsc::Sender<()>,
    channels: Option<mpsc::Sender<Arc<dyn DataChannel>>>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_gathering_state_change(&self, s: RTCIceGatheringState) {
        if s == RTCIceGatheringState::Complete {
            let _ = self.gather.try_send(());
        }
    }
    async fn on_data_channel(&self, c: Arc<dyn DataChannel>) {
        if let Some(tx) = &self.channels {
            let _ = tx.try_send(c);
        }
    }
}

async fn peer(
    port: u16,
    channels: Option<mpsc::Sender<Arc<dyn DataChannel>>>,
) -> Result<(Arc<dyn PeerConnection>, mpsc::Receiver<()>)> {
    let (gtx, grx) = mpsc::channel(1);
    let pc = PeerConnectionBuilder::new()
        .with_configuration(RTCConfigurationBuilder::new().build())
        .with_handler(Arc::new(Handler { gather: gtx, channels }))
        .with_udp_addrs(vec![format!("127.0.0.1:{port}")])
        .build()
        .await?;
    Ok((Arc::new(pc), grx))
}

/// Points every candidate at the proxy port instead of the real peer.
fn rewrite(sdp: &str, port: u16) -> String {
    sdp.lines()
        .filter_map(|l| {
            if let Some(rest) = l.strip_prefix("a=candidate:") {
                let mut f: Vec<String> = rest.split(' ').map(str::to_string).collect();
                if f.len() > 7 && f[2].eq_ignore_ascii_case("udp") && f[4] == "127.0.0.1" {
                    f[5] = port.to_string();
                    return Some(format!("a=candidate:{}", f.join(" ")));
                }
                return None;
            }
            Some(l.to_string())
        })
        .collect::<Vec<_>>()
        .join("\r\n")
        + "\r\n"
}

/// Forwards UDP between the peers, dropping `loss` percent and delaying each
/// packet by `delay`.
async fn proxy(loss: u32, delay: Duration) -> Result<()> {
    let pa = Arc::new(UdpSocket::bind(("127.0.0.1", P_FOR_A)).await?);
    let pb = Arc::new(UdpSocket::bind(("127.0.0.1", P_FOR_B)).await?);
    let a: SocketAddr = ([127, 0, 0, 1], A_PORT).into();
    let b: SocketAddr = ([127, 0, 0, 1], B_PORT).into();
    let rng = Arc::new(AtomicU64::new(0x9E3779B97F4A7C15));
    for (from, to, dest) in [(pa.clone(), pb.clone(), b), (pb, pa, a)] {
        let rng = rng.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            while let Ok((n, _)) = from.recv_from(&mut buf).await {
                let mut x = rng.load(Ordering::Relaxed);
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                rng.store(x, Ordering::Relaxed);
                if (x % 100) < loss as u64 {
                    continue;
                }
                let data = buf[..n].to_vec();
                let to = to.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(delay).await;
                    let _ = to.send_to(&data, dest).await;
                });
            }
        });
    }
    Ok(())
}

async fn wait_open(c: &Arc<dyn DataChannel>) -> Result<()> {
    loop {
        match tokio::time::timeout(Duration::from_secs(20), c.poll()).await? {
            Some(DataChannelEvent::OnOpen) => return Ok(()),
            Some(DataChannelEvent::OnClose) | None => anyhow::bail!("closed"),
            _ => {}
        }
    }
}

async fn run_mode(name: &str, unordered: bool, states: u32) -> Result<()> {
    let (ctx, mut crx) = mpsc::channel(4);
    let (a, mut ga) = peer(A_PORT, None).await?;
    let (b, mut gb) = peer(B_PORT, Some(ctx)).await?;
    // The input channel is negotiated out of band (fixed id on both sides):
    // no in-band OPEN handshake that a lossy, retransmit-free channel could drop.
    let init = unordered.then(|| RTCDataChannelInit {
        ordered: false,
        max_retransmits: Some(0),
        negotiated: Some(7),
        ..Default::default()
    });
    let tx = a.create_data_channel("bench", init.clone()).await?;
    let b_side = match init {
        Some(init) => Some(b.create_data_channel("bench", Some(init)).await?),
        None => None,
    };

    let offer = a.create_offer(None).await?;
    a.set_local_description(offer).await?;
    let _ = tokio::time::timeout(Duration::from_secs(3), ga.recv()).await;
    let offer = rewrite(&a.local_description().await.context("offer")?.sdp, P_FOR_B);
    b.set_remote_description(RTCSessionDescription::offer(offer)?).await?;
    let answer = b.create_answer(None).await?;
    b.set_local_description(answer).await?;
    let _ = tokio::time::timeout(Duration::from_secs(3), gb.recv()).await;
    let answer = rewrite(&b.local_description().await.context("answer")?.sdp, P_FOR_A);
    a.set_remote_description(RTCSessionDescription::answer(answer)?).await?;

    wait_open(&tx).await.context("sender open")?;
    let rx = match b_side {
        Some(c) => c,
        None => tokio::time::timeout(Duration::from_secs(20), crx.recv())
            .await?
            .context("no channel")?,
    };

    let epoch = Instant::now();
    let arrivals: Arc<std::sync::Mutex<HashMap<u32, u64>>> = Default::default();
    let rec = arrivals.clone();
    let reader = tokio::spawn(async move {
        while let Some(ev) = rx.poll().await {
            if let DataChannelEvent::OnMessage(m) = ev {
                if m.data.len() >= 12 {
                    let id = u32::from_le_bytes(m.data[0..4].try_into().unwrap());
                    let sent = u64::from_le_bytes(m.data[4..12].try_into().unwrap());
                    let now = epoch.elapsed().as_micros() as u64;
                    rec.lock().unwrap().entry(id).or_insert(now.saturating_sub(sent));
                }
            }
        }
    });

    let mut sent_at = HashMap::new();
    for id in 0..states {
        let first = epoch.elapsed().as_micros() as u64;
        sent_at.insert(id, first);
        let start = Instant::now();
        loop {
            // The id travels with the time the state first appeared, so a
            // repeat still measures from the real press.
            let mut msg = BytesMut::with_capacity(12);
            msg.extend_from_slice(&id.to_le_bytes());
            msg.extend_from_slice(&first.to_le_bytes());
            tx.send(msg).await?;
            if !unordered {
                break;
            }
            let left = STATE_EVERY.saturating_sub(start.elapsed());
            if left <= REPEAT_EVERY {
                tokio::time::sleep(left).await;
                break;
            }
            tokio::time::sleep(REPEAT_EVERY).await;
        }
        let left = STATE_EVERY.saturating_sub(start.elapsed());
        tokio::time::sleep(left).await;
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    reader.abort();
    let _ = a.close().await;
    let _ = b.close().await;

    let got = arrivals.lock().unwrap();
    let mut lat: Vec<u64> = got.values().copied().collect();
    lat.sort_unstable();
    let pct = |p: f64| lat.get(((lat.len() as f64 - 1.0) * p) as usize).copied().unwrap_or(0) as f64 / 1000.0;
    let over = |ms: u64| lat.iter().filter(|&&v| v > ms * 1000).count();
    println!(
        "{name:<30} arrived {}/{} p50 {:.1} ms p95 {:.1} ms p99 {:.1} ms max {:.1} ms  >100ms {}  >250ms {}",
        lat.len(),
        states,
        pct(0.5),
        pct(0.95),
        pct(0.99),
        pct(1.0),
        over(100),
        over(250),
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let loss: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(5);
    let delay: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(25);
    let states: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(200);
    println!("loss {loss}% each way, one-way delay {delay} ms, {states} states 100 ms apart");
    proxy(loss, Duration::from_millis(delay)).await?;
    let only = args.next().unwrap_or_default();
    if only != "proposed" {
        run_mode("current (ordered, reliable)", false, states).await?;
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    if only != "current" {
        run_mode("proposed (unordered + repeat)", true, states).await?;
    }
    Ok(())
}
