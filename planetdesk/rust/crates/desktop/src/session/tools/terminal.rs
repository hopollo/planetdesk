//! Remote terminal tabs.
//!
//! Every tab is a ConPTY on the host. The client thread buffers raw output in
//! `Shared::terminals`; this panel drains it, strips ANSI escapes and draws a
//! plain monospace transcript. Keeping the protocol plain avoids pulling a full
//! terminal emulator into the desktop controller.

use std::time::{Duration, Instant};

use eframe::egui;
use egui::{Color32, RichText};
use planetdesk_client::Client;

use crate::i18n::{fill, tr, Key, Lang};

const TEXT: Color32 = Color32::from_rgb(232, 236, 255);
const MUTED: Color32 = Color32::from_rgb(138, 147, 178);
const RED: Color32 = Color32::from_rgb(240, 130, 130);
const MAX_TABS: usize = 5;
const MAX_BUFFER: usize = 240_000;

struct Tab {
    id: u32,
    title: String,
    text: String,
    closed: bool,
    exit_code: i32,
    error: String,
}

pub struct TerminalPanel {
    tabs: Vec<Tab>,
    active: usize,
    next_id: u32,
    input: String,
    cols: u32,
    rows: u32,
    last_resize: Instant,
    last_size: (u32, u32),
    started: bool,
}

impl Default for TerminalPanel {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            input: String::new(),
            cols: 100,
            rows: 30,
            last_resize: Instant::now(),
            last_size: (100, 30),
            started: false,
        }
    }
}

impl TerminalPanel {
    /// First draw: open a cmd tab so the panel is useful immediately.
    fn ensure_started(&mut self, client: &Client, lang: Lang) {
        if self.started {
            return;
        }
        self.started = true;
        self.open_shell(client, "cmd", lang);
    }

    fn open_shell(&mut self, client: &Client, shell: &str, lang: Lang) {
        if self.tabs.len() >= MAX_TABS {
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let title = if shell == "powershell" {
            format!("{} {}", tr(lang, Key::PowerShell), id)
        } else {
            format!("{} {}", tr(lang, Key::CommandPrompt), id)
        };
        client.terminal_open(id, self.cols, self.rows, shell.to_string());
        self.tabs.push(Tab {
            id,
            title,
            text: String::new(),
            closed: false,
            exit_code: 0,
            error: String::new(),
        });
        self.active = self.tabs.len() - 1;
    }

    fn close_tab(&mut self, client: &Client, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(index);
        client.terminal_close(tab.id);
        if self.active >= self.tabs.len() && !self.tabs.is_empty() {
            self.active = self.tabs.len() - 1;
        }
    }

    /// Drains host output and status into the local tabs. Called once a frame.
    /// Drains host output even when another tab is visible, keeping the shared
    /// buffers small for a background shell.
    pub fn poll(&mut self, client: &Client) {
        let shared = client.shared();
        let mut shared = shared.lock().unwrap();
        for tab in &mut self.tabs {
            if let Some(remote) = shared.terminals.get_mut(&tab.id) {
                if !remote.output.is_empty() {
                    let bytes = std::mem::take(&mut remote.output);
                    tab.text
                        .push_str(&strip_ansi(&String::from_utf8_lossy(&bytes)));
                    if tab.text.len() > MAX_BUFFER {
                        let cut = tab.text.len() - MAX_BUFFER;
                        let cut = tab.text[cut..]
                            .char_indices()
                            .next()
                            .map(|(at, _)| at + cut)
                            .unwrap_or(0);
                        tab.text.drain(..cut);
                    }
                }
                tab.closed = remote.closed;
                tab.exit_code = remote.exit_code;
                tab.error = remote.error.clone();
            }
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, client: &Client, lang: Lang) {
        self.ensure_started(client, lang);

        ui.horizontal(|ui| {
            ui.heading(tr(lang, Key::Terminal));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(
                        self.tabs.len() < MAX_TABS,
                        egui::Button::new(format!("+ {}", tr(lang, Key::PowerShell))),
                    )
                    .clicked()
                {
                    self.open_shell(client, "powershell", lang);
                }
                if ui
                    .add_enabled(
                        self.tabs.len() < MAX_TABS,
                        egui::Button::new(format!("+ {}", tr(lang, Key::CommandPrompt))),
                    )
                    .clicked()
                {
                    self.open_shell(client, "cmd", lang);
                }
            });
        });
        ui.add_space(4.0);

        let mut close = None;
        ui.horizontal_wrapped(|ui| {
            for (index, tab) in self.tabs.iter().enumerate() {
                let selected = index == self.active;
                let label = if tab.closed {
                    format!("{} (closed)", tab.title)
                } else {
                    tab.title.clone()
                };
                if ui.selectable_label(selected, label).clicked() {
                    self.active = index;
                }
                if ui
                    .small_button("x")
                    .on_hover_text(tr(lang, Key::Close))
                    .clicked()
                {
                    close = Some(index);
                }
                ui.add_space(8.0);
            }
        });
        if let Some(index) = close {
            self.close_tab(client, index);
        }

        ui.add_space(4.0);
        if self.tabs.is_empty() {
            ui.label(RichText::new(tr(lang, Key::SelectDrive)).color(MUTED));
            return;
        }
        self.active = self.active.min(self.tabs.len() - 1);
        let tab = &mut self.tabs[self.active];
        if tab.closed {
            let message = if !tab.error.is_empty() {
                fill(tr(lang, Key::TerminalError), &tab.error)
            } else {
                fill(tr(lang, Key::TerminalClosed), &tab.exit_code.to_string())
            };
            ui.label(RichText::new(message).size(12.0).color(RED));
        }

        let input_height = 30.0;
        let output_height = (ui.available_height() - input_height - 34.0).max(120.0);
        egui::ScrollArea::vertical()
            .id_salt(("terminal-output", tab.id))
            .max_height(output_height)
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let text = if tab.text.is_empty() {
                    "…"
                } else {
                    tab.text.as_str()
                };
                ui.add(
                    egui::Label::new(RichText::new(text).monospace().size(12.0).color(TEXT))
                        .wrap_mode(egui::TextWrapMode::Extend)
                        .selectable(true),
                );
            });

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let response = ui.add_sized(
                [ui.available_width() - 86.0, 26.0],
                egui::TextEdit::singleline(&mut self.input)
                    .font(egui::TextStyle::Monospace)
                    .hint_text(tr(lang, Key::TerminalPlaceholder)),
            );
            let submitted = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if submitted {
                if !tab.closed {
                    let mut data = self.input.clone().into_bytes();
                    data.push(b'\r');
                    client.terminal_input(tab.id, data);
                }
                self.input.clear();
                response.request_focus();
            }
            if ui
                .add_enabled(!tab.closed, egui::Button::new(tr(lang, Key::SendCtrlC)))
                .clicked()
            {
                client.terminal_input(tab.id, vec![3]);
            }
        });
        ui.label(
            RichText::new(tr(lang, Key::TerminalHint))
                .size(11.0)
                .color(MUTED),
        );

        // The host wraps the shell at the size announced at open time. Send a
        // resize only when the local grid genuinely changed, and at most twice
        // a second so a live window drag does not flood the control channel.
        let width = ui.available_width();
        let cols = ((width / 8.0) as u32).clamp(20, 400);
        let rows = ((output_height / 16.0) as u32).clamp(5, 200);
        if (cols, rows) != self.last_size && self.last_resize.elapsed() > Duration::from_millis(500)
        {
            self.last_size = (cols, rows);
            self.last_resize = Instant::now();
            self.cols = cols;
            self.rows = rows;
            for tab in &self.tabs {
                if !tab.closed {
                    client.terminal_resize(tab.id, cols, rows);
                }
            }
        }
    }
}

/// Removes CSI, OSC and the handful of control bytes a remote shell emits.
/// Escape sequences never reach the text renderer, and carriage returns become
/// newlines so progress output stays readable.
pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\u{1b}' => match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    // CSI: consume until a final byte in 0x40..=0x7e.
                    for next in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    // OSC: consume until BEL or ESC \.
                    while let Some(next) = chars.next() {
                        if next == '\u{07}' {
                            break;
                        }
                        if next == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some('(') | Some(')') => {
                    chars.next();
                    chars.next();
                }
                _ => {}
            },
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
            }
            '\u{08}' => {
                out.pop();
            }
            '\u{07}' => {}
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_colour_and_cursor_sequences() {
        assert_eq!(strip_ansi("\u{1b}[31mred\u{1b}[0m text"), "red text");
        assert_eq!(strip_ansi("a\u{1b}[2Kb"), "ab");
        assert_eq!(strip_ansi("\u{1b}]0;title\u{07}ok"), "ok");
    }

    #[test]
    fn normalises_carriage_returns() {
        assert_eq!(strip_ansi("one\rtwo\r\nthree"), "one\ntwo\nthree");
    }
}
