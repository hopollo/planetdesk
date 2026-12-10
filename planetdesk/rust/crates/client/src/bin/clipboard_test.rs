//! Clipboard sync check.
//!
//! Usage:
//!   pd-clipboard-test <addr>                watch host clipboard for changes
//!   pd-clipboard-test <addr> send <text>    push local text to the host

use planetdesk_client::Client;
use std::time::{Duration, Instant};

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let mut args = std::env::args().skip(1);
    let addr = args.next().unwrap_or_else(|| "127.0.0.1:47820".into());
    let mode = args.next();
    let payload = args.next();

    let client = Client::start(addr);
    let shared = client.shared();

    std::thread::sleep(Duration::from_millis(1200));

    if mode.as_deref() == Some("send") {
        let text = payload.unwrap_or_else(|| "planetdesk-clipboard-test".into());
        let sent = client.set_clipboard(text.clone());
        println!("sent {sent} -> \"{text}\"");
        std::thread::sleep(Duration::from_millis(800));
        return Ok(());
    }

    let initial = {
        let guard = shared.lock().unwrap();
        (guard.stats.clipboard.clone(), guard.stats.clipboard_rev)
    };
    println!("initial clipboard rev={} text={:?}", initial.1, initial.0);

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut last_rev = initial.1;
    let mut changed = false;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        let (text, rev) = {
            let guard = shared.lock().unwrap();
            (guard.stats.clipboard.clone(), guard.stats.clipboard_rev)
        };
        if rev != last_rev {
            last_rev = rev;
            changed = true;
            println!("update rev={rev} text={text:?}");
        }
    }
    if !changed {
        println!("no clipboard update received");
        std::process::exit(1);
    }
    Ok(())
}
