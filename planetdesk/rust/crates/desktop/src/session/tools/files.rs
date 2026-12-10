//! Host file browser and transfer panel.
//!
//! File transfer is one chunk per round trip. The panel keeps a tiny state
//! machine and polls the client's shared slots once a frame, so the egui thread
//! never blocks on the network and the window stays responsive.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use eframe::egui;
use egui::{Color32, RichText};
use planetdesk_client::{Client, FileEntry};

use crate::i18n::{fill, tr, Key, Lang};

const TEXT: Color32 = Color32::from_rgb(232, 236, 255);
const MUTED: Color32 = Color32::from_rgb(138, 147, 178);
const RED: Color32 = Color32::from_rgb(240, 130, 130);
const GREEN: Color32 = Color32::from_rgb(88, 214, 141);
const CHUNK: usize = 128 * 1024;

struct Download {
    remote: String,
    local: PathBuf,
    offset: u64,
    total: u64,
    file: File,
    base: u64,
}

struct Upload {
    remote: String,
    offset: u64,
    total: u64,
    source: File,
    base: u64,
    waiting: bool,
}

pub struct FilePanel {
    path: String,
    path_edit: String,
    entries: Vec<FileEntry>,
    loading: bool,
    list_base: u64,
    list_requested: bool,
    status: String,
    error: String,
    download_dir: String,
    download: Option<Download>,
    upload: Option<Upload>,
    local_path: String,
    remote_path: String,
    /// Files dropped on the window, uploaded one after another.
    queued: Vec<(PathBuf, String)>,
}

impl Default for FilePanel {
    fn default() -> Self {
        Self {
            path: String::new(),
            path_edit: String::new(),
            entries: Vec::new(),
            loading: false,
            list_base: 0,
            list_requested: false,
            status: String::new(),
            error: String::new(),
            download_dir: default_download_dir().display().to_string(),
            download: None,
            upload: None,
            local_path: String::new(),
            remote_path: String::new(),
            queued: Vec::new(),
        }
    }
}

impl FilePanel {
    /// Queues dropped files. A bare name goes to the host's received-files
    /// folder; with the panel in view they go to the browsed folder instead.
    pub fn queue(&mut self, client: &Client, paths: Vec<PathBuf>, into_browsed: bool, lang: Lang) {
        for path in paths.into_iter().filter(|p| p.is_file()) {
            let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
                continue;
            };
            let remote = if into_browsed && !self.path.is_empty() {
                join_host_path(&self.path, &name)
            } else {
                name
            };
            self.queued.push((path, remote));
        }
        self.poll(client, lang);
    }

    /// Jumps to a host folder, used when the clipboard lists a file.
    pub fn open(&mut self, client: &Client, path: String) {
        self.enter(client, &path);
    }

    fn request_list(&mut self, client: &Client) {
        self.list_requested = true;
        self.loading = true;
        self.error.clear();
        self.entries.clear();
        self.list_base = client.shared().lock().unwrap().file_lists;
        client.list_files(self.path.clone());
    }

    fn enter(&mut self, client: &Client, path: &str) {
        self.path = path.trim().to_string();
        self.path_edit = self.path.clone();
        self.request_list(client);
    }

    fn go_up(&mut self, client: &Client) {
        let parent = Path::new(&self.path)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        self.enter(client, &parent);
    }

    fn start_download(&mut self, client: &Client, entry: &FileEntry, lang: Lang) {
        if self.download.is_some() {
            self.status = tr(lang, Key::TransferWaiting).to_string();
            return;
        }
        let name = sanitize_name(&entry.name);
        if name.is_empty() {
            self.error = tr(lang, Key::ListingFailed).replacen("{}", "invalid file name", 1);
            return;
        }
        let dir = PathBuf::from(self.download_dir.trim());
        if let Err(e) = fs::create_dir_all(&dir) {
            self.error = fill(tr(lang, Key::TransferFailed), &e.to_string());
            return;
        }
        let local = unique_path(&dir, &name);
        let file = match File::create(&local) {
            Ok(file) => file,
            Err(e) => {
                self.error = fill(tr(lang, Key::TransferFailed), &e.to_string());
                return;
            }
        };
        let base = client.shared().lock().unwrap().file_chunks;
        self.status = format!(
            "{} (0 / {})",
            tr(lang, Key::TransferWaiting),
            format_size(entry.size)
        );
        self.error.clear();
        self.download = Some(Download {
            remote: entry.path.clone(),
            local,
            offset: 0,
            total: entry.size,
            file,
            base,
        });
        if !client.read_file(entry.path.clone(), 0, CHUNK as u32) {
            self.error = fill(tr(lang, Key::TransferFailed), "not connected");
            self.download = None;
        }
    }

    fn start_upload(&mut self, client: &Client, lang: Lang) {
        let local = PathBuf::from(self.local_path.trim());
        let remote = self.remote_path.trim().to_string();
        if !local.is_file() {
            self.error = fill(tr(lang, Key::TransferFailed), "local file does not exist");
            return;
        }
        if remote.is_empty() {
            self.error = fill(tr(lang, Key::TransferFailed), "choose a host destination");
            return;
        }
        let total = fs::metadata(&local).map(|m| m.len()).unwrap_or(0);
        let source = match File::open(&local) {
            Ok(file) => file,
            Err(e) => {
                self.error = fill(tr(lang, Key::TransferFailed), &e.to_string());
                return;
            }
        };
        let base = client.shared().lock().unwrap().file_writes;
        self.error.clear();
        self.status = format!(
            "{} (0 / {})",
            tr(lang, Key::TransferWaiting),
            format_size(total)
        );
        self.upload = Some(Upload {
            remote,
            offset: 0,
            total,
            source,
            base,
            waiting: false,
        });
        self.send_next_upload_chunk(client, lang);
    }

    fn send_next_upload_chunk(&mut self, client: &Client, lang: Lang) {
        let Some(upload) = &mut self.upload else {
            return;
        };
        let mut data = vec![0u8; CHUNK];
        let read = match upload.source.read(&mut data) {
            Ok(read) => read,
            Err(e) => {
                self.error = fill(tr(lang, Key::TransferFailed), &e.to_string());
                self.upload = None;
                return;
            }
        };
        if read == 0 && upload.total > 0 {
            self.error = fill(tr(lang, Key::TransferFailed), "local file ended early");
            self.upload = None;
            return;
        }
        data.truncate(read);
        let truncate = upload.offset == 0;
        upload.base = client.shared().lock().unwrap().file_writes;
        upload.waiting = true;
        if !client.write_file(upload.remote.clone(), upload.offset, data, truncate) {
            upload.waiting = false;
            self.error = fill(tr(lang, Key::TransferFailed), "not connected");
            self.upload = None;
        }
    }

    /// Drains replies even when another tab is visible, so a download or an
    /// upload keeps moving while the user looks at the terminal.
    pub fn poll(&mut self, client: &Client, lang: Lang) {
        if self.upload.is_none() && !self.queued.is_empty() {
            let (local, remote) = self.queued.remove(0);
            self.local_path = local.display().to_string();
            self.remote_path = remote;
            self.start_upload(client, lang);
        }
        let (lists, chunks, writes, listing, chunk, written) = {
            let shared = client.shared();
            let shared = shared.lock().unwrap();
            let lists = shared.file_lists;
            let chunks = shared.file_chunks;
            let writes = shared.file_writes;
            // Payloads are only cloned when this panel is actually waiting for
            // one; otherwise a 128 KB chunk would be copied every frame.
            let listing = (self.loading && lists > self.list_base)
                .then(|| shared.file_list.clone())
                .flatten();
            let chunk = self
                .download
                .as_ref()
                .filter(|download| chunks > download.base)
                .and_then(|_| shared.file_chunk.clone());
            let written = self
                .upload
                .as_ref()
                .filter(|upload| upload.waiting && writes > upload.base)
                .and_then(|_| shared.file_written.clone());
            (lists, chunks, writes, listing, chunk, written)
        };

        if lists > self.list_base {
            self.loading = false;
            if let Some(listing) = listing {
                self.entries = listing.entries;
                self.entries.sort_by(|a, b| {
                    b.is_dir
                        .cmp(&a.is_dir)
                        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                });
                self.error = listing.error;
            }
        }

        if let Some(download) = &mut self.download {
            if chunks > download.base {
                if let Some(chunk) = chunk {
                    if chunk.path == download.remote && !chunk.error.is_empty() {
                        self.error = fill(tr(lang, Key::TransferFailed), &chunk.error);
                        self.download = None;
                    } else if chunk.path == download.remote {
                        let mut failed = None;
                        if chunk.offset != download.offset {
                            failed = Some(format!(
                                "offset mismatch (expected {}, got {})",
                                download.offset, chunk.offset
                            ));
                        } else if let Err(e) = download.file.write_all(&chunk.data) {
                            failed = Some(e.to_string());
                        }
                        if let Some(error) = failed {
                            self.error = fill(tr(lang, Key::TransferFailed), &error);
                            self.download = None;
                        } else {
                            download.offset += chunk.data.len() as u64;
                            download.total = chunk.total.max(download.total);
                            download.base = chunks;
                            self.status = format!(
                                "{} ({} / {})",
                                tr(lang, Key::Download),
                                format_size(download.offset),
                                format_size(download.total)
                            );
                            if chunk.eof || chunk.data.is_empty() {
                                let _ = download.file.flush();
                                self.status = format!(
                                    "{}: {}",
                                    tr(lang, Key::TransferDone),
                                    download.local.display()
                                );
                                self.download = None;
                            } else {
                                client.read_file(
                                    download.remote.clone(),
                                    download.offset,
                                    CHUNK as u32,
                                );
                            }
                        }
                    }
                }
            }
        }

        if let Some(upload) = &mut self.upload {
            if writes > upload.base {
                if let Some(written) = written {
                    if !written.error.is_empty() {
                        self.error = fill(tr(lang, Key::TransferFailed), &written.error);
                        self.upload = None;
                    } else {
                        upload.waiting = false;
                        upload.offset += written.written;
                        self.status = format!(
                            "{} ({} / {})",
                            tr(lang, Key::Upload),
                            format_size(upload.offset),
                            format_size(upload.total)
                        );
                        if upload.offset >= upload.total {
                            self.status =
                                format!("{}: {}", tr(lang, Key::TransferDone), upload.remote);
                            self.upload = None;
                        } else {
                            self.send_next_upload_chunk(client, lang);
                        }
                    }
                }
            }
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, client: &Client, lang: Lang) {
        if !self.list_requested {
            self.request_list(client);
        }

        ui.horizontal(|ui| {
            ui.heading(tr(lang, Key::HostFiles));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(tr(lang, Key::Refresh)).clicked() {
                    self.request_list(client);
                }
                let up_label = ui.add(
                    egui::Button::new(RichText::new(tr(lang, Key::Up)).color(TEXT))
                        .frame(false),
                );
                let up_icon = paint_icon(ui, IconKind::Up);
                if up_label.clicked() || up_icon.clicked() {
                    self.go_up(client);
                }
            });
        });
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(tr(lang, Key::HostPath))
                    .size(12.0)
                    .color(MUTED),
            );
            let response = ui.add_sized(
                [ui.available_width() - 70.0, 24.0],
                egui::TextEdit::singleline(&mut self.path_edit),
            );
            if ui.button("Go").clicked()
                || (response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
            {
                let path = self.path_edit.clone();
                self.enter(client, &path);
            }
        });

        if !self.error.is_empty() {
            ui.label(RichText::new(&self.error).size(12.0).color(RED));
        } else if !self.status.is_empty() {
            ui.label(RichText::new(&self.status).size(12.0).color(GREEN));
        }
        if self.loading {
            ui.label(
                RichText::new(tr(lang, Key::TransferWaiting))
                    .size(12.0)
                    .color(MUTED),
            );
        }

        ui.add_space(6.0);
        egui::Frame::new()
            .fill(Color32::from_rgb(15, 21, 36))
            .stroke(egui::Stroke::new(1.0_f32, Color32::from_rgb(38, 50, 76)))
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::same(6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .id_salt("host-files")
                    .max_height(300.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.entries.is_empty() && !self.loading {
                            let hint = if self.path.is_empty() {
                                tr(lang, Key::SelectDrive)
                            } else {
                                tr(lang, Key::EmptyFolder)
                            };
                            ui.label(RichText::new(hint).size(12.0).color(MUTED));
                        }
                        let mut enter = None;
                        let mut download = None;
                        for entry in &self.entries {
                            ui.horizontal(|ui| {
                                if entry.is_dir {
                                    let kind = if is_drive_root(entry) {
                                        IconKind::Drive
                                    } else {
                                        IconKind::Folder
                                    };
                                    let icon = paint_icon(ui, kind);
                                    let name = ui.add(
                                        egui::Button::new(
                                            RichText::new(&entry.name).color(TEXT),
                                        )
                                        .frame(false),
                                    );
                                    if icon.clicked() || name.clicked() {
                                        enter = Some(entry.path.clone());
                                    }
                                    ui.label(
                                        RichText::new(tr(lang, Key::Folder))
                                            .size(11.0)
                                            .color(MUTED),
                                    );
                                } else {
                                    paint_icon(ui, IconKind::File);
                                    ui.label(RichText::new(&entry.name).size(13.0).color(TEXT));
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .add_enabled(
                                                    self.download.is_none(),
                                                    egui::Button::new(tr(lang, Key::Download)),
                                                )
                                                .clicked()
                                            {
                                                download = Some(entry.clone());
                                            }
                                            ui.label(
                                                RichText::new(format_size(entry.size))
                                                    .size(11.0)
                                                    .color(MUTED),
                                            );
                                        },
                                    );
                                }
                            });
                        }
                        if let Some(path) = enter {
                            self.enter(client, &path);
                        }
                        if let Some(entry) = download {
                            self.start_download(client, &entry, lang);
                        }
                    });
            });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(tr(lang, Key::DownloadFolder))
                    .size(12.0)
                    .color(MUTED),
            );
            ui.add_sized(
                [ui.available_width(), 24.0],
                egui::TextEdit::singleline(&mut self.download_dir),
            );
        });

        ui.add_space(12.0);
        ui.separator();
        ui.add_space(6.0);
        ui.heading(tr(lang, Key::UploadHeading));
        ui.label(
            RichText::new(tr(lang, Key::DropFile))
                .size(12.0)
                .color(MUTED),
        );
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(tr(lang, Key::LocalFile))
                    .size(12.0)
                    .color(MUTED),
            );
            ui.add_sized(
                [ui.available_width(), 24.0],
                egui::TextEdit::singleline(&mut self.local_path),
            );
        });
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(tr(lang, Key::RemoteFile))
                    .size(12.0)
                    .color(MUTED),
            );
            ui.add_sized(
                [ui.available_width() - 86.0, 24.0],
                egui::TextEdit::singleline(&mut self.remote_path),
            );
            if ui
                .add_enabled(
                    self.upload.is_none(),
                    egui::Button::new(tr(lang, Key::Upload)),
                )
                .clicked()
            {
                self.start_upload(client, lang);
            }
        });

        ui.ctx().request_repaint_after(Duration::from_millis(80));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IconKind {
    Folder,
    File,
    Drive,
    Up,
}

/// A drive root can only be a letter followed by a colon ("C:").
fn is_drive_root(entry: &FileEntry) -> bool {
    let name = entry.name.as_bytes();
    name.len() == 2 && name[0].is_ascii_alphabetic() && name[1] == b':'
}

/// Paints a small vector icon instead of relying on an emoji glyph: the
/// default egui font set has no emoji coverage on Windows, so stand-in text
/// (the old `"[]"` prefix) rendered as empty boxes.
fn paint_icon(ui: &mut egui::Ui, kind: IconKind) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        match kind {
            IconKind::Folder => {
                let body_color = Color32::from_rgb(240, 184, 66);
                let edge = Color32::from_rgb(182, 128, 30);
                let tab = egui::Rect::from_min_size(
                    egui::pos2(rect.left() + 1.0, rect.top() + 2.0),
                    egui::vec2(7.0, 5.0),
                );
                painter.rect_filled(tab, egui::CornerRadius::same(1), body_color);
                let body = egui::Rect::from_min_size(
                    egui::pos2(rect.left() + 1.0, rect.top() + 4.0),
                    egui::vec2(14.0, 10.0),
                );
                painter.rect_filled(body, egui::CornerRadius::same(2), body_color);
                painter.rect_stroke(
                    body,
                    egui::CornerRadius::same(2),
                    egui::Stroke::new(1.0_f32, edge),
                    egui::StrokeKind::Inside,
                );
            }
            IconKind::File => {
                let page = Color32::from_rgb(214, 222, 242);
                let fold = Color32::from_rgb(176, 186, 214);
                let edge = Color32::from_rgb(138, 149, 184);
                let stroke = egui::Stroke::new(1.0_f32, edge);
                let left = rect.left() + 2.5;
                let right = rect.right() - 2.5;
                let top = rect.top() + 1.5;
                let bottom = rect.bottom() - 1.5;
                let cut = 5.0;
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        egui::pos2(left, top),
                        egui::pos2(right - cut, top),
                        egui::pos2(right, top + cut),
                        egui::pos2(right, bottom),
                        egui::pos2(left, bottom),
                    ],
                    page,
                    stroke,
                ));
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        egui::pos2(right - cut, top),
                        egui::pos2(right - cut, top + cut),
                        egui::pos2(right, top + cut),
                    ],
                    fold,
                    stroke,
                ));
            }
            IconKind::Drive => {
                let body_color = Color32::from_rgb(96, 110, 148);
                let edge = Color32::from_rgb(160, 174, 208);
                let body = egui::Rect::from_min_size(
                    egui::pos2(rect.left() + 1.0, rect.top() + 3.0),
                    egui::vec2(14.0, 10.0),
                );
                painter.rect_filled(body, egui::CornerRadius::same(2), body_color);
                painter.rect_stroke(
                    body,
                    egui::CornerRadius::same(2),
                    egui::Stroke::new(1.0_f32, edge),
                    egui::StrokeKind::Inside,
                );
                painter.line_segment(
                    [
                        egui::pos2(body.left() + 2.0, body.top() + 4.0),
                        egui::pos2(body.right() - 2.0, body.top() + 4.0),
                    ],
                    egui::Stroke::new(1.0_f32, edge),
                );
                painter.circle_filled(
                    egui::pos2(body.right() - 3.0, body.bottom() - 3.0),
                    1.4,
                    Color32::from_rgb(88, 214, 141),
                );
            }
            IconKind::Up => {
                let stroke = egui::Stroke::new(1.8_f32, Color32::from_rgb(214, 222, 242));
                let cx = rect.center().x;
                let tip = rect.top() + 3.0;
                painter.line_segment(
                    [egui::pos2(cx, rect.bottom() - 2.0), egui::pos2(cx, tip)],
                    stroke,
                );
                painter.line_segment(
                    [egui::pos2(cx - 4.0, tip + 4.0), egui::pos2(cx, tip)],
                    stroke,
                );
                painter.line_segment(
                    [egui::pos2(cx + 4.0, tip + 4.0), egui::pos2(cx, tip)],
                    stroke,
                );
            }
        }
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn default_download_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .map(|profile| profile.join("Downloads"))
        .unwrap_or_else(|| std::env::temp_dir().join("PlanetDesk"))
}

fn sanitize_name(name: &str) -> String {
    name.rsplit(['\\', '/'])
        .next()
        .unwrap_or(name)
        .chars()
        .filter(|ch| !matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        .collect::<String>()
        .trim()
        .to_string()
}

fn join_host_path(directory: &str, name: &str) -> String {
    let directory = directory.trim().trim_end_matches(['\\', '/']);
    if directory.is_empty() {
        name.to_string()
    } else {
        format!("{directory}\\{name}")
    }
}

/// Never overwrite an earlier download: "report.pdf" becomes "report (1).pdf".
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let stem = Path::new(name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name);
    let extension = Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| format!(".{extension}"))
        .unwrap_or_default();
    for index in 1..10_000 {
        let candidate = dir.join(format!("{stem} ({index}){extension}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    first
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_human_readable() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(128 * 1024), "128.0 KB");
    }

    #[test]
    fn drive_roots_get_the_drive_icon() {
        let drive = FileEntry {
            name: "C:".into(),
            path: "C:\\".into(),
            is_dir: true,
            size: 0,
            mtime: 0,
        };
        let folder = FileEntry {
            name: "Home".into(),
            path: "C:\\Users\\me".into(),
            is_dir: true,
            size: 0,
            mtime: 0,
        };
        assert!(is_drive_root(&drive));
        assert!(!is_drive_root(&folder));
    }

    #[test]
    fn names_cannot_escape_the_download_folder() {
        assert_eq!(sanitize_name("..\\..\\boot.ini"), "boot.ini");
        assert_eq!(sanitize_name("report?.txt"), "report.txt");
    }

    #[test]
    fn host_paths_use_windows_separators() {
        assert_eq!(
            join_host_path("C:\\Users\\me", "a.txt"),
            "C:\\Users\\me\\a.txt"
        );
        assert_eq!(join_host_path("", "a.txt"), "a.txt");
    }
}
