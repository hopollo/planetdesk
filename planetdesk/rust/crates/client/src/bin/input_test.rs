//! Headless input loop test: drives the host's injector and prints what it sent.
//!
//! Usage: pd-input-test <addr> [seconds]
//!
//! Pair it with `pd-cursor.ps1` (or GetCursorPos) to confirm the remote desktop
//! really moved its cursor, i.e. the whole path client -> QUIC -> inject works.

use planetdesk_client::Client;
use planetdesk_protocol::{v1, Envelope};
use std::time::{Duration, Instant};

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let mut args = std::env::args().skip(1);
    let addr = args.next().unwrap_or_else(|| "127.0.0.1:47820".into());
    let secs: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(6);

    let client = Client::start(addr);
    let deadline = Instant::now() + Duration::from_secs(secs);

    // Give the session time to negotiate capture before sending input.
    std::thread::sleep(Duration::from_millis(1500));

    let steps = [
        (0.25_f32, 0.25_f32),
        (0.75, 0.25),
        (0.75, 0.75),
        (0.25, 0.75),
    ];
    for (x, y) in steps {
        if Instant::now() >= deadline {
            break;
        }
        pointer(&client, x, y, 0);
        println!("pointer -> {x:.2},{y:.2}");
        std::thread::sleep(Duration::from_millis(400));
    }

    // Left click at the last position, then a scroll notch.
    pointer(&client, 0.5, 0.5, 1);
    std::thread::sleep(Duration::from_millis(120));
    pointer(&client, 0.5, 0.5, 0);
    println!("click at 0.50,0.50");

    let scroll = Envelope {
        seq: 0,
        body: Some(v1::envelope::Body::InputScroll(v1::InputScroll {
            dx: 0,
            dy: 120,
        })),
    };
    client.send(scroll);

    // Shift+A: the host keyboard state should register the modifier chain.
    for (sc, down) in [(0x2Au32, true), (0x1E, true), (0x1E, false), (0x2A, false)] {
        let key = Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::InputKey(v1::InputKey {
                scancode: sc,
                down,
                modifiers: 0,
                text: String::new(),
            })),
        };
        client.send(key);
        println!("key {sc:#04x} down={down}");
        std::thread::sleep(Duration::from_millis(40));
    }

    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn pointer(client: &Client, x: f32, y: f32, buttons: u32) {
    let env = Envelope {
        seq: 0,
        body: Some(v1::envelope::Body::InputPointer(v1::InputPointer {
            x,
            y,
            buttons,
            absolute: true,
            modifiers: 0,
            relative: false,
            move_dx: 0,
            move_dy: 0,
        })),
    };
    client.send(env);
}
