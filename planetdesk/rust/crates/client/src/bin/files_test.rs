//! Exercises the host file browser end to end: list the drives, descend into a
//! folder, download a file chunk by chunk, then upload it back under a new name
//! and compare the bytes.
//!
//! Usage: pd-files-test <addr> [remote-dir]

use planetdesk_client::Client;
use std::time::{Duration, Instant};

const CHUNK: u32 = 128 * 1024;

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();

    let mut args = std::env::args().skip(1);
    let addr = args.next().unwrap_or_else(|| "127.0.0.1:47820".into());
    let remote_dir = args.next().unwrap_or_else(|| "C:\\Users\\Public".into());

    let client = Client::start(addr);
    let shared = client.shared();
    std::thread::sleep(Duration::from_millis(1500));

    // 1. Drives.
    let drives = wait_listing(&client, &shared, "", Duration::from_secs(5))?;
    println!(
        "drives: {:?}",
        drives
            .entries
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>()
    );
    if drives.entries.is_empty() {
        println!("FAIL: no drives listed");
        std::process::exit(1);
    }

    // 2. A real directory with content.
    let listing = wait_listing(&client, &shared, &remote_dir, Duration::from_secs(5))?;
    if !listing.error.is_empty() {
        println!("FAIL: listing {} -> {}", listing.path, listing.error);
        std::process::exit(1);
    }
    let folders = listing.entries.iter().filter(|e| e.is_dir).count();
    println!(
        "listing {}: {} entries ({} folders)",
        listing.path,
        listing.entries.len(),
        folders
    );
    let Some(file) = listing
        .entries
        .iter()
        .find(|e| !e.is_dir && e.size > 0)
        .cloned()
    else {
        println!("FAIL: no file to download in {}", listing.path);
        std::process::exit(1);
    };
    println!("downloading {} ({} bytes)", file.path, file.size);

    // 3. Download in chunks.
    let started = Instant::now();
    let mut data: Vec<u8> = Vec::with_capacity(file.size as usize);
    let mut offset = 0u64;
    while offset < file.size {
        let before = shared.lock().unwrap().file_chunks;
        client.read_file(file.path.clone(), offset, CHUNK);
        let chunk = wait_chunk(&shared, before, Duration::from_secs(10))?;
        if !chunk.error.is_empty() {
            println!("FAIL: read {} at {} -> {}", chunk.path, offset, chunk.error);
            std::process::exit(1);
        }
        if chunk.data.is_empty() {
            break;
        }
        offset += chunk.data.len() as u64;
        data.extend_from_slice(&chunk.data);
        if chunk.eof {
            break;
        }
    }
    let secs = started.elapsed().as_secs_f32().max(0.001);
    println!(
        "downloaded {} bytes in {:.2}s ({:.1} MiB/s)",
        data.len(),
        secs,
        data.len() as f32 / 1_048_576.0 / secs
    );
    if data.len() as u64 != file.size {
        println!("FAIL: short read {} != {}", data.len(), file.size);
        std::process::exit(1);
    }

    // 4. Upload it back under a new name and compare the bytes.
    let target = format!(
        "{}\\planetdesk-filetest.bin",
        listing.path.trim_end_matches('\\')
    );
    let up_started = Instant::now();
    let mut written = 0u64;
    while written < data.len() as u64 {
        let stop = (written + CHUNK as u64).min(data.len() as u64);
        let slice = data[written as usize..stop as usize].to_vec();
        let before = shared.lock().unwrap().file_writes;
        client.write_file(target.clone(), written, slice, written == 0);
        let done = wait_written(&shared, before, Duration::from_secs(10))?;
        if !done.error.is_empty() {
            println!("FAIL: write at {} -> {}", written, done.error);
            std::process::exit(1);
        }
        if done.written == 0 {
            println!("FAIL: host wrote 0 bytes at offset {written}");
            std::process::exit(1);
        }
        written = stop;
    }
    let up_secs = up_started.elapsed().as_secs_f32().max(0.001);
    println!(
        "uploaded {} bytes to {} in {:.2}s ({:.1} MiB/s)",
        written,
        target,
        up_secs,
        written as f32 / 1_048_576.0 / up_secs
    );

    let local = std::fs::read(&file.path)?;
    let remote = std::fs::read(&target)?;
    let same = local == remote;
    println!(
        "verdict: bytes match={} ({} vs {}) -> {}",
        same,
        local.len(),
        remote.len(),
        if same { "OK" } else { "FAIL" }
    );
    if !same {
        std::process::exit(1);
    }
    let _ = std::fs::remove_file(&target);
    println!("cleaned up {}", target);
    Ok(())
}

fn wait_listing(
    client: &Client,
    shared: &planetdesk_client::SharedHandle,
    path: &str,
    timeout: Duration,
) -> anyhow::Result<planetdesk_client::FileListing> {
    client.list_files(path.to_string());
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        let guard = shared.lock().unwrap();
        if let Some(list) = guard.file_list.as_ref() {
            if path.is_empty() || list.path.eq_ignore_ascii_case(path) {
                return Ok(list.clone());
            }
        }
    }
    anyhow::bail!("timed out listing {path}")
}

fn wait_chunk(
    shared: &planetdesk_client::SharedHandle,
    after: u64,
    timeout: Duration,
) -> anyhow::Result<planetdesk_client::FileChunk> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        let guard = shared.lock().unwrap();
        if guard.file_chunks > after {
            if let Some(chunk) = guard.file_chunk.as_ref() {
                return Ok(chunk.clone());
            }
        }
    }
    anyhow::bail!("timed out waiting for a file chunk")
}

fn wait_written(
    shared: &planetdesk_client::SharedHandle,
    after: u64,
    timeout: Duration,
) -> anyhow::Result<planetdesk_client::FileWritten> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        let guard = shared.lock().unwrap();
        if guard.file_writes > after {
            if let Some(done) = guard.file_written.as_ref() {
                return Ok(done.clone());
            }
        }
    }
    anyhow::bail!("timed out waiting for an upload ack")
}
