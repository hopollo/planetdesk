//! Dev-only LAN file drop: GET /<name> serves files from the share dir,
//! PUT /<name> (curl -T file http://pc:8765/) stores into <dir>\inbox.
//! Build: rustc -O lanshare.rs   Run: lanshare <dir> [port]
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = PathBuf::from(args.get(1).map(String::as_str).unwrap_or("."));
    let port = args.get(2).map(String::as_str).unwrap_or("8765");
    let inbox = dir.join("inbox");
    std::fs::create_dir_all(&inbox).ok();
    let listener = TcpListener::bind(format!("0.0.0.0:{port}")).expect("bind");
    println!("lanshare serving {} on :{port}", dir.display());
    for stream in listener.incoming().flatten() {
        let dir = dir.clone();
        let inbox = inbox.clone();
        std::thread::spawn(move || {
            let _ = handle(stream, &dir, &inbox);
        });
    }
}

fn safe(name: &str) -> Option<String> {
    let n = name.trim_start_matches('/').replace("%20", " ");
    let n = n.rsplit('/').next()?.to_string();
    (!n.is_empty() && !n.contains("..") && !n.contains('\\')).then_some(n)
}

fn handle(mut s: std::net::TcpStream, dir: &Path, inbox: &Path) -> std::io::Result<()> {
    let mut r = BufReader::new(s.try_clone()?);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("/").to_string();
    let mut len = 0usize;
    loop {
        let mut h = String::new();
        r.read_line(&mut h)?;
        if h.trim().is_empty() {
            break;
        }
        if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
            len = v.trim().parse().unwrap_or(0);
        }
    }
    let peer = s.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    match method.as_str() {
        "PUT" | "POST" => {
            let name = safe(&path).unwrap_or_else(|| "upload.bin".into());
            let mut body = vec![0u8; len];
            r.read_exact(&mut body)?;
            std::fs::write(inbox.join(&name), &body)?;
            println!("{peer} uploaded {name} ({len} bytes)");
            write!(s, "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nok\n")
        }
        _ => {
            if path == "/" {
                let mut list = String::new();
                for e in std::fs::read_dir(dir)?.flatten() {
                    if e.path().is_file() {
                        list.push_str(&e.file_name().to_string_lossy());
                        list.push('\n');
                    }
                }
                return write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{list}", list.len());
            }
            match safe(&path).map(|n| dir.join(n)).and_then(|p| std::fs::read(p).ok()) {
                Some(data) => {
                    println!("{peer} downloaded {path}");
                    write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n\r\n", data.len())?;
                    s.write_all(&data)
                }
                None => write!(s, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"),
            }
        }
    }
}
