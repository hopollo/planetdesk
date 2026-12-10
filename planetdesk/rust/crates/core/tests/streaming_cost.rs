//! Measured cost of the streaming hot path helpers.
//!
//! Every number is produced by running the real helpers against a counting
//! allocator, so the "allocs/call" and "bytes/call" columns are exact.
//!
//! `legacy_*` reproduce the code that shipped before the streaming
//! optimization so the run prints before/after side by side:
//!
//!     cargo test --release -p planetdesk-core --test streaming_cost -- --nocapture

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bytes::{BufMut, Bytes, BytesMut};
use planetdesk_core::frame::{
    decode_frame, decode_video_with_ts, encode_envelope, encode_video_ts, KIND_VIDEO,
    VIDEO_FLAG_HOST_TS, VIDEO_FLAG_KEYFRAME,
};
use planetdesk_protocol::v1;
use planetdesk_protocol::Envelope;

static ALLOCS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);

struct Counting;

// The test binary is single-threaded apart from the lock test, which does its
// own timing and does not read the counters.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        System.alloc(layout)
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        System.alloc_zeroed(layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        System.realloc(ptr, layout, new_size)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

struct Cost {
    ns: f64,
    allocs: f64,
    bytes: f64,
}

fn measure<F: FnMut()>(iters: u32, mut f: F) -> Cost {
    for _ in 0..(iters / 10).max(2) {
        f();
    }
    let a0 = ALLOCS.load(Ordering::Relaxed);
    let b0 = BYTES.load(Ordering::Relaxed);
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed();
    let a1 = ALLOCS.load(Ordering::Relaxed);
    let b1 = BYTES.load(Ordering::Relaxed);
    Cost {
        ns: elapsed.as_nanos() as f64 / iters as f64,
        allocs: (a1 - a0) as f64 / iters as f64,
        bytes: (b1 - b0) as f64 / iters as f64,
    }
}

fn report(name: &str, cost: &Cost) {
    println!(
        "{name:<34} {:>9.0} ns  {:>5.2} allocs  {:>8.0} B",
        cost.ns, cost.allocs, cost.bytes
    );
}

// ---------------------------------------------------------------------------
// The code as it shipped before this optimization.
// ---------------------------------------------------------------------------

fn legacy_encode_frame(kind: u8, body: &[u8]) -> BytesMut {
    let mut out = BytesMut::with_capacity(body.len() + 5);
    out.put_u8(kind);
    out.put_u32(body.len() as u32);
    out.extend_from_slice(body);
    out
}

fn legacy_encode_video_ts(data: &[u8], keyframe: bool, host_send_us: u64) -> BytesMut {
    let mut body = BytesMut::with_capacity(data.len() + 9);
    let flags = VIDEO_FLAG_HOST_TS | if keyframe { VIDEO_FLAG_KEYFRAME } else { 0 };
    body.put_u8(flags);
    body.put_u64_le(host_send_us);
    body.extend_from_slice(data);
    legacy_encode_frame(KIND_VIDEO, &body)
}

fn legacy_encode_envelope(env: &Envelope) -> BytesMut {
    let body = prost::Message::encode_to_vec(env);
    legacy_encode_frame(0, &body)
}

// ---------------------------------------------------------------------------

fn ping() -> Envelope {
    Envelope {
        seq: 7,
        body: Some(v1::envelope::Body::Ping(v1::Ping { sent_us: 7 })),
    }
}

#[test]
fn streaming_cost() {
    // Typical 1080p60 H.264 access unit measured from a live session.
    let frame = vec![0x5au8; 64 * 1024];
    let pong = ping();

    println!("\n== host capture -> encode -> send ==");
    // Before: frame buffer, body buffer, to_vec() into the queue.
    report(
        "video encode: legacy (+to_vec)",
        &measure(2_000, || {
            let out = legacy_encode_video_ts(&frame, false, 42).to_vec();
            black_box(out.len());
        }),
    );
    // After: one allocation, handed to the writer as BytesMut.
    report(
        "video encode: single pass",
        &measure(2_000, || {
            let out = encode_video_ts(&frame, false, 42);
            black_box(out.len());
        }),
    );

    println!("\n== host control frames ==");
    report(
        "envelope: legacy (+to_vec)",
        &measure(50_000, || {
            let out = legacy_encode_envelope(&pong).to_vec();
            black_box(out.len());
        }),
    );
    report(
        "envelope: single pass",
        &measure(50_000, || {
            let out = encode_envelope(&pong).unwrap();
            black_box(out.len());
        }),
    );

    println!("\n== controller receive -> parse -> decode ==");
    let wire = encode_video_ts(&frame, false, 42);
    let wire = Bytes::copy_from_slice(&wire[..]);
    let mut buf = BytesMut::with_capacity(256 * 1024);
    report(
        "recv+parse one 64 KiB frame",
        &measure(2_000, || {
            buf.extend_from_slice(&wire);
            let (kind, body) = decode_frame(&mut buf).unwrap().unwrap();
            black_box(kind);
            let (_, _, data) = decode_video_with_ts(&body).unwrap();
            black_box(data.len());
        }),
    );
    println!("(the socket read itself is absorbed by extend_from_slice: 1 copy)");

    println!("\n== relay browser -> PC forwarding ==");
    let datagram = Bytes::copy_from_slice(&frame);
    report(
        "forward: legacy to_vec + copy",
        &measure(20_000, || {
            let owned = datagram.to_vec();
            let out = BytesMut::from(&owned[..]);
            black_box(out.len());
        }),
    );
    report(
        "forward: one copy into send buffer",
        &measure(20_000, || {
            let out = BytesMut::from(&datagram[..]);
            black_box(out.len());
        }),
    );

    println!("\n== controller pd_poll_frame publish/copy ==");
    // Synthetic: the UI thread copying a 1080p RGBA frame either while holding
    // the shared lock or after taking an Arc out of it. Reports how long the
    // decode thread is blocked from publishing the next picture.
    let pixels = vec![0u8; 1920 * 1080 * 4];
    let blocked_under = publish_blocked(ArcOfFrame::plain(pixels.clone()), false);
    let blocked_after = publish_blocked(ArcOfFrame::plain(pixels.clone()), true);
    println!(
        "publisher blocked per frame (mean): under lock {:>7.1} us, Arc out of lock {:>5.1} us",
        blocked_under.as_secs_f64() * 1e6,
        blocked_after.as_secs_f64() * 1e6
    );
}

/// Models the two locking shapes: the consumer copies the frame while holding
/// the mutex, or clones an `Arc` out of the mutex and copies it outside.
fn publish_blocked(frame: ArcOfFrame, copy_outside: bool) -> Duration {
    use std::sync::Mutex;
    let shared = std::sync::Arc::new(Mutex::new(Some(frame)));
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut out = vec![0u8; 1920 * 1080 * 4];

    let consumer = {
        let shared = shared.clone();
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if copy_outside {
                    let taken = shared.lock().unwrap().as_ref().map(|f| f.handle());
                    if let Some(handle) = taken {
                        out.copy_from_slice(&handle[..]);
                    }
                } else {
                    let guard = shared.lock().unwrap();
                    if let Some(frame) = guard.as_ref() {
                        out.copy_from_slice(frame.pixels());
                    }
                }
                std::thread::yield_now();
            }
        })
    };

    // Total time the publisher spends blocked; a single worst case is dominated
    // by scheduler noise, the mean per frame is what the stream actually feels.
    let mut total = Duration::ZERO;
    let frames = 60;
    for _ in 0..frames {
        let start = Instant::now();
        *shared.lock().unwrap() = Some(ArcOfFrame::plain(vec![0u8; 1920 * 1080 * 4]));
        total += start.elapsed();
    }
    stop.store(true, Ordering::Relaxed);
    consumer.join().unwrap();
    total / frames
}

/// Small stand-in for the two publish shapes.
struct ArcOfFrame(std::sync::Arc<Vec<u8>>);

impl ArcOfFrame {
    fn plain(pixels: Vec<u8>) -> Self {
        Self(std::sync::Arc::new(pixels))
    }

    fn pixels(&self) -> &[u8] {
        &self.0
    }

    fn handle(&self) -> std::sync::Arc<Vec<u8>> {
        self.0.clone()
    }
}

impl std::ops::Deref for ArcOfFrame {
    type Target = std::sync::Arc<Vec<u8>>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
