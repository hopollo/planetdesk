//! Automatic text clipboard sync: copy on one side, paste on
//! the other. Host changes arrive as `ClipboardNotify` (stats.clipboard_rev);
//! local changes are polled with arboard twice a second while focused.

use std::time::{Duration, Instant};

use planetdesk_client::Client;

const POLL: Duration = Duration::from_millis(500);

#[derive(Default)]
pub struct ClipSync {
    /// Last text we know both sides agree on, to avoid echo loops.
    last: Option<String>,
    remote_rev: u64,
    next_poll: Option<Instant>,
    clipboard: Option<arboard::Clipboard>,
}

impl ClipSync {
    pub fn tick(&mut self, client: &Client, focused: bool) {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        let Some(clipboard) = self.clipboard.as_mut() else {
            return;
        };

        // Host -> this PC.
        let remote = {
            let shared = client.shared();
            let shared = shared.lock().unwrap();
            (shared.stats.clipboard_rev != self.remote_rev)
                .then(|| (shared.stats.clipboard_rev, shared.stats.clipboard.clone()))
        };
        if let Some((rev, text)) = remote {
            self.remote_rev = rev;
            if let Some(text) = text.filter(|t| !t.is_empty()) {
                if self.last.as_deref() != Some(&text) && clipboard.set_text(text.clone()).is_ok() {
                    self.last = Some(text);
                }
            }
        }

        // This PC -> host, only while the session window is in front.
        if !focused {
            return;
        }
        let now = Instant::now();
        if self.next_poll.is_some_and(|t| now < t) {
            return;
        }
        self.next_poll = Some(now + POLL);
        let Ok(text) = clipboard.get_text() else {
            return;
        };
        if text.is_empty() {
            return;
        }
        if self.last.as_ref() != Some(&text) && client.set_clipboard(text.clone()) {
            self.last = Some(text);
        }
    }
}
