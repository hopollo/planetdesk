//! Remote assistance: the partner's device ID plus its one-time code.
//!
//! The helper types the ID and code shown on the other PC. A short LAN sweep
//! turns the ID into an address when the host is on this network; otherwise the
//! session starts with no address and the client's relay rendezvous finds the
//! host by ID. The code is the credential and never leaves the encrypted
//! session (see `docs/assist-relay.md`), so this panel only validates shape and
//! hands the pair to the session view.

use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui;
use egui::{Color32, CornerRadius, Margin, RichText, Stroke};

use planetdesk_core::discovery::{self, HostInfo};

use crate::i18n::{tr, Key, Lang};

const CARD: Color32 = Color32::from_rgb(18, 30, 58);
const BORDER: Color32 = Color32::from_rgb(36, 56, 100);
const MUTED: Color32 = Color32::from_rgb(140, 160, 200);
const WARNING: Color32 = Color32::from_rgb(240, 180, 110);

/// A validated pair plus where the session should dial.
pub struct AssistRun {
    /// Display name for the session header (host name, or the grouped ID).
    pub name: String,
    /// LAN address, or empty to go straight to the relay rendezvous.
    pub address: String,
    pub device_id: String,
    pub code: String,
}

/// The assistance page: two fields, a start button and the discovery result.
#[derive(Default)]
pub struct AssistPanel {
    device_id: String,
    code: String,
    error: Option<String>,
    searching: bool,
    scan: Option<Receiver<Option<HostInfo>>>,
    pending: Option<(String, String)>,
    run: Option<AssistRun>,
}

impl AssistPanel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Draws the page and returns a session request when discovery finished.
    pub fn ui(&mut self, ui: &mut egui::Ui, lang: Lang) -> Option<AssistRun> {
        self.poll(lang);

        ui.heading(tr(lang, Key::AssistanceHeading));
        ui.add_space(8.0);
        ui.label(
            RichText::new(tr(lang, Key::AssistanceBody))
                .size(13.0)
                .color(MUTED),
        );
        ui.add_space(18.0);

        egui::Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(tr(lang, Key::AssistanceId))
                        .size(12.0)
                        .color(MUTED),
                );
                ui.add_space(2.0);
                ui.add_enabled(
                    !self.searching,
                    egui::TextEdit::singleline(&mut self.device_id)
                        .hint_text("123 456 789")
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(12.0);
                ui.label(
                    RichText::new(tr(lang, Key::AssistanceCode))
                        .size(12.0)
                        .color(MUTED),
                );
                ui.add_space(2.0);
                let code = ui.add_enabled(
                    !self.searching,
                    egui::TextEdit::singleline(&mut self.code)
                        .hint_text("123 456")
                        .desired_width(f32::INFINITY),
                );

                if code.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    self.start(lang);
                }

                if let Some(error) = &self.error {
                    ui.add_space(10.0);
                    ui.label(RichText::new(error).size(12.0).color(WARNING));
                }

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    let label = if self.searching {
                        tr(lang, Key::AssistanceSearching)
                    } else {
                        tr(lang, Key::AssistanceStart)
                    };
                    if ui
                        .add_enabled(
                            !self.searching,
                            egui::Button::new(label)
                                .fill(Color32::from_rgb(28, 58, 128))
                                .corner_radius(CornerRadius::same(8)),
                        )
                        .clicked()
                    {
                        self.start(lang);
                    }
                    if self.searching {
                        ui.add(egui::Spinner::new().size(16.0));
                    }
                });
            });

        if self.searching {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        } else {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }

        self.run.take()
    }

    /// Validates the pair, then resolves the ID on the LAN in a worker thread.
    fn start(&mut self, lang: Lang) {
        if self.searching {
            return;
        }
        let Some((device_id, code)) = parse(&self.device_id, &self.code) else {
            self.error = Some(tr(lang, Key::AssistanceNeedsBoth).to_string());
            return;
        };
        self.error = None;
        self.searching = true;
        self.pending = Some((device_id.clone(), code));

        let (tx, rx) = channel();
        self.scan = Some(rx);
        let spawned = std::thread::Builder::new()
            .name("pd-assist-scan".into())
            .spawn(move || {
                let found = discovery::scan(Duration::from_millis(1200))
                    .into_iter()
                    .find(|host| digits(&host.id) == device_id);
                let _ = tx.send(found);
            });
        if let Err(e) = spawned {
            self.scan = None;
            self.pending = None;
            self.searching = false;
            self.error = Some(e.to_string());
        }
    }

    fn poll(&mut self, lang: Lang) {
        let Some(scan) = &self.scan else {
            return;
        };
        match scan.try_recv() {
            Ok(found) => {
                self.scan = None;
                self.searching = false;
                let Some((device_id, code)) = self.pending.take() else {
                    return;
                };
                self.finish(lang, device_id, code, found);
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.scan = None;
                self.pending = None;
                self.searching = false;
                self.error = Some(tr(lang, Key::AssistanceNotFound).to_string());
            }
        }
    }

    fn finish(&mut self, lang: Lang, device_id: String, code: String, found: Option<HostInfo>) {
        match found {
            Some(host) => {
                self.run = Some(AssistRun {
                    name: host.name,
                    address: host.address,
                    device_id,
                    code,
                });
            }
            None => {
                // Off this network there is no broadcast; the relay can still
                // pair by ID, but only when an address is configured.
                if planetdesk_client::relay_address().is_some() {
                    self.run = Some(AssistRun {
                        name: format!("PC {}", group_id(&device_id)),
                        address: String::new(),
                        device_id,
                        code,
                    });
                } else {
                    self.error = Some(tr(lang, Key::AssistanceRelayMissing).to_string());
                }
            }
        }
    }
}

/// Digits only, capped at `max`. Helpers paste IDs grouped as "123 456 789".
fn normalize(input: &str, max: usize) -> String {
    input
        .chars()
        .filter(char::is_ascii_digit)
        .take(max)
        .collect()
}

fn digits(input: &str) -> String {
    input.chars().filter(char::is_ascii_digit).collect()
}

/// The host advertises a 9-digit ID and a 6-digit code, both optional grouped.
fn parse(device_id: &str, code: &str) -> Option<(String, String)> {
    let device_id = normalize(device_id, 9);
    let code = normalize(code, 6);
    (device_id.len() == 9 && code.len() == 6).then_some((device_id, code))
}

/// "123456789" reads as "123 456 789", the way the host shows it.
fn group_id(device_id: &str) -> String {
    if device_id.len() == 9 {
        format!(
            "{} {} {}",
            &device_id[0..3],
            &device_id[3..6],
            &device_id[6..9]
        )
    } else {
        device_id.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separators_are_accepted_and_stripped() {
        assert_eq!(
            parse("123 456 789", "12-34-56"),
            Some(("123456789".into(), "123456".into()))
        );
        assert_eq!(
            parse("123-456-789", "123 456"),
            Some(("123456789".into(), "123456".into()))
        );
    }

    #[test]
    fn wrong_lengths_are_refused() {
        assert_eq!(parse("12345678", "123456"), None);
        assert_eq!(parse("123456789", "12345"), None);
        assert_eq!(parse("", ""), None);
    }

    #[test]
    fn extra_digits_are_truncated_to_the_host_shape() {
        assert_eq!(
            parse("1234567890", "1234567"),
            Some(("123456789".into(), "123456".into()))
        );
    }

    #[test]
    fn ids_are_grouped_for_display() {
        assert_eq!(group_id("123456789"), "123 456 789");
        assert_eq!(group_id("12345"), "12345");
    }
}
