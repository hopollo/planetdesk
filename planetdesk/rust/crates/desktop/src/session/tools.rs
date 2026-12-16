//! Session tools: control center, host files, terminal tabs and clipboard.
//!
//! These panels share the `Client` owned by `SessionView`. They never perform
//! blocking network work on the UI thread: requests are queued through the
//! client and replies are polled from its shared state once a frame.

pub mod files;
pub mod terminal;

use std::borrow::Cow;
use std::path::Path;

use eframe::egui;
use egui::{Color32, CornerRadius, RichText, Stroke, TextureHandle};
use image::ImageEncoder;
use planetdesk_client::{Client, FileEntry};

use crate::i18n::{tr, Key, Lang};
use files::FilePanel;
use terminal::TerminalPanel;

const TEXT: Color32 = Color32::from_rgb(236, 244, 255);
const MUTED: Color32 = Color32::from_rgb(140, 160, 200);
const RED: Color32 = Color32::from_rgb(240, 130, 130);
const GREEN: Color32 = Color32::from_rgb(88, 214, 141);
const CARD: Color32 = Color32::from_rgb(18, 30, 58);
const BORDER: Color32 = Color32::from_rgb(36, 56, 100);

const QUALITY: [(&str, u32); 4] = [
    ("Efficient", 2_500),
    ("Performance 1080P", 8_100),
    ("Quality", 16_000),
    ("Ultra", 25_000),
];
const FRAME_RATES: [u32; 7] = [30, 60, 90, 120, 144, 165, 240];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolTab {
    Desktop,
    Control,
    Files,
    Terminal,
    Clipboard,
}

impl ToolTab {
    fn label(self, lang: Lang) -> &'static str {
        match self {
            Self::Desktop => tr(lang, Key::DesktopTab),
            Self::Control => tr(lang, Key::ControlTab),
            Self::Files => tr(lang, Key::Files),
            Self::Terminal => tr(lang, Key::Terminal),
            Self::Clipboard => tr(lang, Key::ClipboardTab),
        }
    }
}

pub struct Tools {
    pub tab: ToolTab,
    files: FilePanel,
    terminal: TerminalPanel,
    quality: usize,
    fps: usize,
    codec: String,
    fullscreen: bool,
    privacy: bool,
    audio: bool,
    controls_synced: bool,
    pending_power: Option<i32>,
    clip: ClipboardState,
}

impl Tools {
    pub fn new(tab: ToolTab) -> Self {
        Self {
            tab,
            files: FilePanel::default(),
            terminal: TerminalPanel::default(),
            quality: 1,
            fps: 1,
            codec: "h264".to_string(),
            fullscreen: false,
            privacy: false,
            audio: !crate::audio::muted(),
            controls_synced: false,
            pending_power: None,
            clip: ClipboardState::default(),
        }
    }

    pub fn tab_bar(&mut self, ui: &mut egui::Ui, lang: Lang) {
        ui.horizontal_wrapped(|ui| {
            for tab in [
                ToolTab::Desktop,
                ToolTab::Control,
                ToolTab::Files,
                ToolTab::Terminal,
                ToolTab::Clipboard,
            ] {
                let selected = self.tab == tab;
                let text = RichText::new(tab.label(lang))
                    .size(13.0)
                    .color(if selected { TEXT } else { MUTED });
                let button = egui::Button::new(text)
                    .fill(if selected {
                        Color32::from_rgb(28, 58, 128)
                    } else {
                        Color32::TRANSPARENT
                    })
                    .corner_radius(CornerRadius::same(7));
                if ui.add(button).clicked() {
                    self.tab = tab;
                }
            }
        });
    }

    /// Drains background work for every tool, even the hidden ones.
    pub fn poll(&mut self, client: &Client, lang: Lang) {
        self.files.poll(client, lang);
        self.terminal.poll(client);
    }

    /// Queues files dropped on the window. With the Files tab open they land
    /// in the browsed folder, otherwise in the host's received-files folder.
    pub fn drop_files(&mut self, client: &Client, paths: Vec<std::path::PathBuf>, lang: Lang) {
        let into_browsed = self.tab == ToolTab::Files;
        self.files.queue(client, paths, into_browsed, lang);
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, client: &Client, lang: Lang) {
        match self.tab {
            ToolTab::Desktop => {}
            ToolTab::Control => self.control_ui(ui, client, lang),
            ToolTab::Files => self.files.ui(ui, client, lang),
            ToolTab::Terminal => self.terminal.ui(ui, client, lang),
            ToolTab::Clipboard => {
                let reveal = self.clipboard_ui(ui, client, lang);
                if let Some(path) = reveal {
                    self.files.open(client, parent_path(&path));
                    self.tab = ToolTab::Files;
                }
            }
        }
    }

    fn control_ui(&mut self, ui: &mut egui::Ui, client: &Client, lang: Lang) {
        let snapshot = StatsSnapshot::read(client);
        if !self.controls_synced {
            self.controls_synced = true;
            if snapshot.req_fps > 0 {
                self.fps = FRAME_RATES
                    .iter()
                    .position(|fps| *fps == snapshot.req_fps)
                    .unwrap_or(1);
            }
            if snapshot.req_kbps > 0 {
                self.quality = QUALITY
                    .iter()
                    .position(|(_, kbps)| *kbps == snapshot.req_kbps)
                    .unwrap_or(1);
            }
            if !snapshot.req_codec.is_empty() {
                self.codec = snapshot.req_codec.clone();
            }
        }

        ui.heading(tr(lang, Key::ControlHeading));
        ui.label(
            RichText::new(tr(lang, Key::ControlBody))
                .size(12.0)
                .color(MUTED),
        );
        ui.add_space(10.0);

        egui::Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                section(ui, tr(lang, Key::Quality));
                ui.horizontal(|ui| {
                    ui.label(RichText::new(tr(lang, Key::Quality)).size(13.0).color(TEXT));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mut changed = false;
                        if ui.button("+").clicked() && self.quality + 1 < QUALITY.len() {
                            self.quality += 1;
                            changed = true;
                        }
                        ui.label(
                            RichText::new(QUALITY[self.quality].0)
                                .size(13.0)
                                .strong()
                                .color(TEXT),
                        );
                        if ui.button("-").clicked() && self.quality > 0 {
                            self.quality -= 1;
                            changed = true;
                        }
                        if changed {
                            client.set_quality(FRAME_RATES[self.fps], QUALITY[self.quality].1);
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr(lang, Key::FrameRate))
                            .size(13.0)
                            .color(TEXT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mut changed = false;
                        let max_hz = snapshot
                            .displays
                            .iter()
                            .find(|d| d.index == snapshot.display_index)
                            .map(|d| d.refresh_hz)
                            .filter(|hz| *hz > 0)
                            .unwrap_or(240);
                        // Highest rate the remote panel can show, never offered above.
                        let top = FRAME_RATES
                            .iter()
                            .rposition(|fps| *fps <= max_hz + 1)
                            .unwrap_or(0);
                        if self.fps > top {
                            self.fps = top;
                            changed = true;
                        }
                        if ui
                            .add_enabled(self.fps < top, egui::Button::new("+"))
                            .on_hover_text(format!("max {max_hz} Hz"))
                            .clicked()
                        {
                            self.fps += 1;
                            changed = true;
                        }
                        ui.label(
                            RichText::new(format!("{} fps", FRAME_RATES[self.fps]))
                                .size(13.0)
                                .strong()
                                .color(TEXT),
                        );
                        if ui.button("-").clicked() && self.fps > 0 {
                            self.fps -= 1;
                            changed = true;
                        }
                        if changed {
                            client.set_quality(FRAME_RATES[self.fps], QUALITY[self.quality].1);
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new(tr(lang, Key::Codec)).size(13.0).color(TEXT));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(if self.codec == "hevc" {
                                "H.265 (HEVC)"
                            } else {
                                "H.264"
                            })
                            .clicked()
                        {
                            self.codec = if self.codec == "hevc" {
                                "h264".to_string()
                            } else {
                                "hevc".to_string()
                            };
                            client.set_codec(&self.codec);
                        }
                    });
                });

                ui.add_space(10.0);
                section(ui, tr(lang, Key::Monitor));
                if snapshot.displays.is_empty() {
                    ui.label(
                        RichText::new(tr(lang, Key::NoMonitors))
                            .size(12.0)
                            .color(MUTED),
                    );
                } else {
                    ui.horizontal_wrapped(|ui| {
                        for (number, display) in
                            ordered_displays(&snapshot.displays).into_iter().enumerate()
                        {
                            let selected = display.index == snapshot.display_index;
                            let name = if display.name.is_empty() {
                                format!("Monitor {}", number + 1)
                            } else {
                                display.name.clone()
                            };
                            let label = if display.width > 0 {
                                format!("{} · {}×{}", name, display.width, display.height)
                            } else {
                                name
                            };
                            if ui.selectable_label(selected, label).clicked() {
                                client.select_display(display.index);
                            }
                        }
                    });
                    if snapshot.virtual_display_active {
                        ui.label(
                            RichText::new("Virtual monitor is active")
                                .size(12.0)
                                .color(GREEN),
                        );
                    } else if !snapshot.virtual_display_error.is_empty() {
                        ui.label(
                            RichText::new(&snapshot.virtual_display_error)
                                .size(12.0)
                                .color(RED),
                        );
                    }
                }

                ui.add_space(10.0);
                section(ui, tr(lang, Key::Window));
                ui.horizontal_wrapped(|ui| {
                    let fullscreen = if self.fullscreen {
                        tr(lang, Key::ExitFullscreen)
                    } else {
                        tr(lang, Key::Fullscreen)
                    };
                    if ui.button(fullscreen).clicked() {
                        self.fullscreen = !self.fullscreen;
                        ui.ctx()
                            .send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
                    }
                    if ui.button(tr(lang, Key::ShowDesktop)).clicked() {
                        client.system(9);
                    }
                    if ui.button(tr(lang, Key::TaskView)).clicked() {
                        client.system(10);
                    }
                    if ui.button(tr(lang, Key::CtrlAltDel)).clicked() {
                        send_ctrl_alt_del(client);
                    }
                });

                ui.add_space(10.0);
                section(ui, tr(lang, Key::Power));
                ui.horizontal_wrapped(|ui| {
                    for (key, kind) in [
                        (Key::Lock, 1),
                        (Key::Restart, 3),
                        (Key::Shutdown, 4),
                        (Key::Sleep, 5),
                        (Key::Mute, 6),
                        (Key::Unmute, 7),
                        (Key::TaskManager, 8),
                    ] {
                        if ui.button(tr(lang, key)).clicked() {
                            if matches!(kind, 3 | 4) && self.pending_power != Some(kind) {
                                self.pending_power = Some(kind);
                            } else {
                                client.system(kind);
                                self.pending_power = None;
                            }
                        }
                    }
                });
                if self.pending_power.is_some() {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(tr(lang, Key::ConfirmAction))
                                .size(11.0)
                                .color(RED),
                        );
                        if ui.button(tr(lang, Key::Cancel)).clicked() {
                            self.pending_power = None;
                        }
                    });
                }

                ui.add_space(10.0);
                section(ui, tr(lang, Key::PrivacyScreen));
                let mut privacy = self.privacy;
                if ui
                    .checkbox(&mut privacy, tr(lang, Key::PrivacyScreen))
                    .changed()
                {
                    self.privacy = privacy;
                    client.set_privacy_screen(privacy);
                }
                ui.label(
                    RichText::new(tr(lang, Key::PrivacyBody))
                        .size(11.0)
                        .color(MUTED),
                );

                ui.add_space(10.0);
                section(ui, tr(lang, Key::Audio));
                let mut audio = self.audio;
                if ui.checkbox(&mut audio, tr(lang, Key::Audio)).changed() {
                    self.audio = audio;
                    crate::audio::set_muted(!audio);
                    client.set_audio(audio);
                }
                ui.label(
                    RichText::new(tr(lang, Key::AudioBody))
                        .size(11.0)
                        .color(MUTED),
                );
            });

        ui.add_space(10.0);
        egui::Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                section(ui, tr(lang, Key::StreamStats));
                let monitor = snapshot
                    .displays
                    .iter()
                    .find(|display| display.index == snapshot.display_index)
                    .map(|display| display.name.clone())
                    .unwrap_or_else(|| format!("Monitor {}", snapshot.display_index + 1));
                stat_row(ui, "FPS", &format!("{:.0}", snapshot.fps));
                stat_row(ui, "Bitrate", &format!("{} kbps", snapshot.kbps));
                stat_row(ui, "Round trip", &format!("{:.1} ms", snapshot.rtt_ms));
                stat_row(
                    ui,
                    "Picture",
                    &format!("{}×{}", snapshot.width, snapshot.height),
                );
                stat_row(ui, "Codec", &snapshot.codec);
                stat_row(ui, "Monitor", &monitor);
                stat_row(
                    ui,
                    "Decoder",
                    if snapshot.decoder.is_empty() {
                        "—"
                    } else {
                        &snapshot.decoder
                    },
                );
            });
    }

    fn clipboard_ui(&mut self, ui: &mut egui::Ui, client: &Client, lang: Lang) -> Option<String> {
        let snapshot = self.clip.poll(ui.ctx(), client);
        let mut reveal = None;

        ui.heading(tr(lang, Key::HostClipboard));
        ui.add_space(6.0);
        egui::Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if snapshot.text.is_empty() && snapshot.image.is_none() && snapshot.files.is_empty()
                {
                    ui.label(
                        RichText::new(tr(lang, Key::ClipboardEmpty))
                            .size(12.0)
                            .color(MUTED),
                    );
                }
                if !snapshot.text.is_empty() {
                    let mut host_text = snapshot.text.clone();
                    ui.add(
                        egui::TextEdit::multiline(&mut host_text)
                            .desired_rows(5)
                            .desired_width(f32::INFINITY)
                            .interactive(false),
                    );
                    ui.horizontal(|ui| {
                        if ui.button(tr(lang, Key::CopyHere)).clicked() {
                            ui.ctx().copy_text(snapshot.text.clone());
                            self.clip.status = tr(lang, Key::Copied).to_string();
                        }
                    });
                }
                if self.clip.image_texture.is_some() {
                    let mut copy_image = false;
                    if let Some(texture) = &self.clip.image_texture {
                        let size = texture.size_vec2();
                        let width = ui.available_width().min(420.0);
                        let scale = (width / size.x).min(1.0);
                        ui.add(egui::Image::new(texture).fit_to_exact_size(size * scale));
                        copy_image = ui.button(tr(lang, Key::CopyHere)).clicked();
                    }
                    if copy_image {
                        match copy_png_to_local(&self.clip.image_png) {
                            Ok(()) => self.clip.status = tr(lang, Key::Copied).to_string(),
                            Err(error) => self.clip.error = error,
                        }
                    }
                }
                if !snapshot.files.is_empty() {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(tr(lang, Key::ClipFiles))
                            .size(12.0)
                            .color(MUTED),
                    );
                    for file in &snapshot.files {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&file.name).size(12.0).color(TEXT));
                            if ui.button(tr(lang, Key::Files)).clicked() {
                                reveal = Some(file.path.clone());
                            }
                        });
                    }
                }
            });

        ui.add_space(12.0);
        ui.heading(tr(lang, Key::ClipText));
        ui.add(
            egui::TextEdit::multiline(&mut self.clip.send_text)
                .desired_rows(5)
                .desired_width(f32::INFINITY)
                .hint_text(tr(lang, Key::ClipText)),
        );
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.clip.send_text.is_empty(),
                    egui::Button::new(tr(lang, Key::SendToPc)),
                )
                .clicked()
            {
                client.set_clipboard(self.clip.send_text.clone());
                self.clip.status = tr(lang, Key::ClipboardSent).to_string();
            }
            if ui.button(tr(lang, Key::ReadLocal)).clicked() {
                match read_local_clipboard(client) {
                    Ok(LocalClipboard::Text(text)) => self.clip.send_text = text,
                    Ok(LocalClipboard::ImageSent) => {
                        self.clip.status = tr(lang, Key::ClipboardSent).to_string()
                    }
                    Ok(LocalClipboard::Empty) => {
                        self.clip.status = tr(lang, Key::ClipboardEmpty).to_string()
                    }
                    Err(error) => self.clip.error = error,
                }
            }
        });

        if !self.clip.error.is_empty() {
            ui.label(RichText::new(&self.clip.error).size(12.0).color(RED));
        } else if !self.clip.status.is_empty() {
            ui.label(RichText::new(&self.clip.status).size(12.0).color(GREEN));
        }
        reveal
    }
}

struct StatsSnapshot {
    fps: f32,
    kbps: u32,
    rtt_ms: f32,
    width: u32,
    height: u32,
    codec: String,
    decoder: String,
    display_index: u32,
    displays: Vec<planetdesk_client::DisplayRow>,
    req_fps: u32,
    req_kbps: u32,
    req_codec: String,
    virtual_display_active: bool,
    virtual_display_error: String,
}

impl StatsSnapshot {
    fn read(client: &Client) -> Self {
        let shared = client.shared();
        let shared = shared.lock().unwrap();
        Self {
            fps: shared.stats.fps,
            kbps: shared.stats.kbps,
            rtt_ms: shared.stats.rtt_ms(),
            width: shared.stats.width,
            height: shared.stats.height,
            codec: shared.stats.codec.clone(),
            decoder: shared.decoder.clone(),
            display_index: shared.stats.display_index,
            displays: shared.stats.displays.clone(),
            req_fps: shared.stats.req_fps,
            req_kbps: shared.stats.req_kbps,
            req_codec: shared.stats.req_codec.clone(),
            virtual_display_active: shared.stats.virtual_display_active,
            virtual_display_error: shared.stats.virtual_display_error.clone(),
        }
    }
}

#[derive(Default)]
struct ClipboardState {
    send_text: String,
    image_rev: u64,
    image_png: Vec<u8>,
    image_texture: Option<TextureHandle>,
    status: String,
    error: String,
}

struct ClipboardSnapshot {
    text: String,
    image: Option<Vec<u8>>,
    files: Vec<FileEntry>,
}

impl ClipboardState {
    fn poll(&mut self, ctx: &egui::Context, client: &Client) -> ClipboardSnapshot {
        let (text, image, image_rev, files) = {
            let shared = client.shared();
            let shared = shared.lock().unwrap();
            (
                shared.stats.clipboard.clone().unwrap_or_default(),
                shared.stats.clipboard_image.clone(),
                shared.stats.clipboard_image_rev,
                shared.stats.clipboard_files.clone(),
            )
        };

        if image_rev != self.image_rev {
            self.image_rev = image_rev;
            self.image_texture = None;
            self.image_png = image.clone().unwrap_or_default();
            if let Some(png) = &image {
                self.image_texture = decode_texture(ctx, png);
            }
        }

        ClipboardSnapshot { text, image, files }
    }
}

fn decode_texture(ctx: &egui::Context, png: &[u8]) -> Option<TextureHandle> {
    let image = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?;
    let rgba = image.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
    Some(ctx.load_texture("clipboard-image", color, egui::TextureOptions::LINEAR))
}

fn copy_png_to_local(png: &[u8]) -> Result<(), String> {
    let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?
        .to_rgba8();
    let data = arboard::ImageData {
        width: image.width() as usize,
        height: image.height() as usize,
        bytes: Cow::Owned(image.into_raw()),
    };
    let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    clipboard.set_image(data).map_err(|e| e.to_string())
}

enum LocalClipboard {
    Text(String),
    ImageSent,
    Empty,
}

fn read_local_clipboard(client: &Client) -> Result<LocalClipboard, String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    if let Ok(text) = clipboard.get_text() {
        return Ok(LocalClipboard::Text(text));
    }
    if let Ok(image) = clipboard.get_image() {
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(
                &image.bytes,
                image.width as u32,
                image.height as u32,
                image::ExtendedColorType::Rgba8,
            )
            .map_err(|e| e.to_string())?;
        if client.set_clipboard_image(png) {
            return Ok(LocalClipboard::ImageSent);
        }
    }
    Ok(LocalClipboard::Empty)
}

fn send_ctrl_alt_del(client: &Client) {
    const CTRL: u32 = 0x1D;
    const ALT: u32 = 0x38;
    const DEL: u32 = 0x53;
    client.key(CTRL, true);
    client.key(ALT, true);
    client.key(DEL, true);
    client.key(DEL, false);
    client.key(ALT, false);
    client.key(CTRL, false);
}

fn parent_path(path: &str) -> String {
    Path::new(path)
        .parent()
        .map(|parent| parent.display().to_string())
        .unwrap_or_default()
}

fn section(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text.to_uppercase()).size(10.0).color(MUTED));
    ui.add_space(4.0);
}

fn stat_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.0).color(MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(value).size(12.0).color(TEXT));
        });
    });
}

/// Host displays with the main monitor first and virtual ones last, so
/// "Monitor 1" is always the main screen, matching the phone app.
fn ordered_displays(
    displays: &[planetdesk_client::DisplayRow],
) -> Vec<&planetdesk_client::DisplayRow> {
    let mut list: Vec<_> = displays.iter().collect();
    list.sort_by_key(|d| {
        let rank = if d.virtual_display {
            2
        } else if d.primary {
            0
        } else {
            1
        };
        (rank, d.index)
    });
    list
}

#[cfg(test)]
mod order_tests {
    use super::ordered_displays;
    use planetdesk_client::DisplayRow;

    fn row(index: u32, primary: bool, virtual_display: bool) -> DisplayRow {
        DisplayRow {
            index,
            primary,
            virtual_display,
            ..Default::default()
        }
    }

    #[test]
    fn primary_first_virtual_last() {
        let rows = [
            row(0, false, true),
            row(1, false, false),
            row(2, true, false),
        ];
        let order: Vec<u32> = ordered_displays(&rows).iter().map(|d| d.index).collect();
        assert_eq!(order, [2, 1, 0]);
    }
}
