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

const TEXT: Color32 = Color32::from_rgb(236, 244, 255);
const MUTED: Color32 = Color32::from_rgb(140, 160, 200);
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
    /// Local pane: the folder on this PC that downloads land in.
    local_dir: String,
    local_edit: String,
    local_entries: Vec<FileEntry>,
    local_error: String,
    local_selected: Option<usize>,
    remote_selected: Option<usize>,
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
            local_dir: default_download_dir().display().to_string(),
            local_edit: String::new(),
            local_entries: Vec::new(),
            local_error: String::new(),
            local_selected: None,
            remote_selected: None,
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
            let Some(name) = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string)
            else {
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
        self.remote_selected = None;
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
        let dir = if self.local_dir.trim().is_empty() {
            default_download_dir()
        } else {
            PathBuf::from(self.local_dir.trim())
        };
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
        let mut reload_local = false;
        let mut reload_remote = false;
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
                                reload_local = true;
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
                            reload_remote = true;
                        } else {
                            self.send_next_upload_chunk(client, lang);
                        }
                    }
                }
            }
        }
        // Like WinSCP, the side that received a file shows it right away.
        if reload_local {
            self.reload_local();
        }
        if reload_remote && self.upload.is_none() && self.queued.is_empty() {
            self.request_list(client);
        }
    }

    /// Lists the local pane's folder. An empty path lists the drives.
    fn reload_local(&mut self) {
        self.local_edit = self.local_dir.clone();
        self.local_selected = None;
        match list_local(&self.local_dir) {
            Ok(entries) => {
                self.local_entries = entries;
                self.local_error.clear();
            }
            Err(error) => {
                self.local_entries.clear();
                self.local_error = error;
            }
        }
    }

    fn enter_local(&mut self, path: &str) {
        self.local_dir = path.trim().to_string();
        self.reload_local();
    }

    fn local_up(&mut self) {
        let parent = Path::new(&self.local_dir)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        self.enter_local(&parent);
    }

    /// Sends the selected local file into the folder open on the right.
    fn upload_selected(&mut self, client: &Client, lang: Lang) {
        let Some(entry) = self
            .local_selected
            .and_then(|index| self.local_entries.get(index))
            .filter(|entry| !entry.is_dir)
            .cloned()
        else {
            return;
        };
        if self.path.trim().is_empty() {
            self.error = fill(
                tr(lang, Key::TransferFailed),
                tr(lang, Key::OpenRemoteFolder),
            );
            return;
        }
        self.queued.push((
            PathBuf::from(&entry.path),
            join_host_path(&self.path, &entry.name),
        ));
        self.poll(client, lang);
    }

    fn download_selected(&mut self, client: &Client, lang: Lang) {
        let Some(entry) = self
            .remote_selected
            .and_then(|index| self.entries.get(index))
            .filter(|entry| !entry.is_dir)
            .cloned()
        else {
            return;
        };
        self.start_download(client, &entry, lang);
    }

    /// WinSCP layout: this PC on the left, the remote PC on the right, a
    /// transfer bar at the bottom. Double-click opens a folder or sends a file
    /// to the other side.
    pub fn ui(&mut self, ui: &mut egui::Ui, client: &Client, lang: Lang) {
        if !self.list_requested {
            self.request_list(client);
            self.reload_local();
        }

        let local_file = self
            .local_selected
            .and_then(|i| self.local_entries.get(i))
            .is_some_and(|e| !e.is_dir);
        let remote_file = self
            .remote_selected
            .and_then(|i| self.entries.get(i))
            .is_some_and(|e| !e.is_dir);

        // Room for the status bar under the panes.
        let list_height = (ui.available_height() - 118.0).max(160.0);
        let mut action: Option<PaneAction> = None;

        ui.columns(2, |columns| {
            // ---- Local (left) ----
            let ui = &mut columns[0];
            pane_title(ui, tr(lang, Key::LocalPane), &computer_label());
            ui.horizontal(|ui| {
                if paint_icon(ui, IconKind::Up)
                    .on_hover_text(tr(lang, Key::Up))
                    .clicked()
                {
                    action = Some(PaneAction::LocalUp);
                }
                if ui
                    .small_button(tr(lang, Key::Refresh))
                    .on_hover_text(tr(lang, Key::Refresh))
                    .clicked()
                {
                    action = Some(PaneAction::LocalRefresh);
                }
                let send = ui
                    .add_enabled(
                        local_file && self.upload.is_none(),
                        egui::Button::new(format!("{} »", tr(lang, Key::Upload))),
                    )
                    .on_hover_text(tr(lang, Key::UploadHint));
                if send.clicked() {
                    action = Some(PaneAction::Upload);
                }
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.local_edit)
                        .desired_width(ui.available_width()),
                );
                if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    action = Some(PaneAction::LocalGo);
                }
            });
            if !self.local_error.is_empty() {
                ui.label(RichText::new(&self.local_error).size(12.0).color(RED));
            }
            let has_parent = !self.local_dir.is_empty();
            match file_table(
                ui,
                "local-files",
                &self.local_entries,
                &mut self.local_selected,
                has_parent,
                list_height,
                lang,
            ) {
                Some(Row::Parent) => action = Some(PaneAction::LocalUp),
                Some(Row::Open(index)) => {
                    if let Some(entry) = self.local_entries.get(index) {
                        action = Some(if entry.is_dir {
                            PaneAction::LocalEnter(entry.path.clone())
                        } else {
                            PaneAction::Upload
                        });
                    }
                }
                None => {}
            }

            // ---- Remote (right) ----
            let ui = &mut columns[1];
            pane_title(ui, tr(lang, Key::RemotePane), tr(lang, Key::HostFiles));
            ui.horizontal(|ui| {
                if paint_icon(ui, IconKind::Up)
                    .on_hover_text(tr(lang, Key::Up))
                    .clicked()
                {
                    action = Some(PaneAction::RemoteUp);
                }
                if ui
                    .small_button(tr(lang, Key::Refresh))
                    .on_hover_text(tr(lang, Key::Refresh))
                    .clicked()
                {
                    action = Some(PaneAction::RemoteRefresh);
                }
                let fetch = ui
                    .add_enabled(
                        remote_file && self.download.is_none(),
                        egui::Button::new(format!("« {}", tr(lang, Key::Download))),
                    )
                    .on_hover_text(tr(lang, Key::DownloadHint));
                if fetch.clicked() {
                    action = Some(PaneAction::Download);
                }
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.path_edit)
                        .desired_width(ui.available_width()),
                );
                if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    action = Some(PaneAction::RemoteGo);
                }
            });
            if self.loading {
                ui.label(
                    RichText::new(tr(lang, Key::TransferWaiting))
                        .size(12.0)
                        .color(MUTED),
                );
            }
            let has_parent = !self.path.is_empty();
            match file_table(
                ui,
                "host-files",
                &self.entries,
                &mut self.remote_selected,
                has_parent,
                list_height,
                lang,
            ) {
                Some(Row::Parent) => action = Some(PaneAction::RemoteUp),
                Some(Row::Open(index)) => {
                    if let Some(entry) = self.entries.get(index) {
                        action = Some(if entry.is_dir {
                            PaneAction::RemoteEnter(entry.path.clone())
                        } else {
                            PaneAction::Download
                        });
                    }
                }
                None => {}
            }
        });

        match action {
            Some(PaneAction::LocalUp) => self.local_up(),
            Some(PaneAction::LocalRefresh) => self.reload_local(),
            Some(PaneAction::LocalGo) => {
                let path = self.local_edit.clone();
                self.enter_local(&path);
            }
            Some(PaneAction::LocalEnter(path)) => self.enter_local(&path),
            Some(PaneAction::RemoteUp) => self.go_up(client),
            Some(PaneAction::RemoteRefresh) => self.request_list(client),
            Some(PaneAction::RemoteGo) => {
                let path = self.path_edit.clone();
                self.enter(client, &path);
            }
            Some(PaneAction::RemoteEnter(path)) => self.enter(client, &path),
            Some(PaneAction::Upload) => self.upload_selected(client, lang),
            Some(PaneAction::Download) => self.download_selected(client, lang),
            None => {}
        }

        // ---- Transfer bar ----
        ui.add_space(8.0);
        egui::Frame::new()
            .fill(Color32::from_rgb(12, 20, 40))
            .stroke(egui::Stroke::new(1.0_f32, Color32::from_rgb(36, 56, 100)))
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let progress = self
                    .download
                    .as_ref()
                    .map(|d| {
                        (
                            tr(lang, Key::Download),
                            d.remote.as_str(),
                            d.offset,
                            d.total,
                        )
                    })
                    .or_else(|| {
                        self.upload
                            .as_ref()
                            .map(|u| (tr(lang, Key::Upload), u.remote.as_str(), u.offset, u.total))
                    });
                match progress {
                    Some((verb, name, done, total)) => {
                        let file = name.rsplit(['\\', '/']).next().unwrap_or(name);
                        ui.label(
                            RichText::new(format!(
                                "{verb}: {file}  ({} / {})",
                                format_size(done),
                                format_size(total)
                            ))
                            .size(12.0)
                            .color(TEXT),
                        );
                        let fraction = if total == 0 {
                            0.0
                        } else {
                            done as f32 / total as f32
                        };
                        ui.add(egui::ProgressBar::new(fraction).show_percentage());
                    }
                    None if !self.error.is_empty() => {
                        ui.label(RichText::new(&self.error).size(12.0).color(RED));
                    }
                    None if !self.status.is_empty() => {
                        ui.label(RichText::new(&self.status).size(12.0).color(GREEN));
                    }
                    None => {
                        ui.label(
                            RichText::new(tr(lang, Key::DropFile))
                                .size(12.0)
                                .color(MUTED),
                        );
                    }
                }
                if !self.queued.is_empty() {
                    ui.label(
                        RichText::new(fill(
                            tr(lang, Key::QueuedFiles),
                            &self.queued.len().to_string(),
                        ))
                        .size(11.0)
                        .color(MUTED),
                    );
                }
            });

        ui.ctx().request_repaint_after(Duration::from_millis(80));
    }
}

enum PaneAction {
    LocalUp,
    LocalRefresh,
    LocalGo,
    LocalEnter(String),
    RemoteUp,
    RemoteRefresh,
    RemoteGo,
    RemoteEnter(String),
    Upload,
    Download,
}

/// What a double-click asked for in a file table.
enum Row {
    Parent,
    Open(usize),
}

fn computer_label() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

fn pane_title(ui: &mut egui::Ui, title: &str, detail: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).size(14.0).strong().color(TEXT));
        ui.label(RichText::new(detail).size(12.0).color(MUTED));
    });
}

const ROW_HEIGHT: f32 = 22.0;
const SIZE_COL: f32 = 78.0;
const DATE_COL: f32 = 118.0;

/// A WinSCP-like table: Name, Size, Changed. Click selects, double-click opens.
fn file_table(
    ui: &mut egui::Ui,
    id: &str,
    entries: &[FileEntry],
    selected: &mut Option<usize>,
    has_parent: bool,
    height: f32,
    lang: Lang,
) -> Option<Row> {
    let mut result = None;
    egui::Frame::new()
        .fill(Color32::from_rgb(12, 20, 40))
        .stroke(egui::Stroke::new(1.0_f32, Color32::from_rgb(36, 56, 100)))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::same(4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Column headers.
            let (header, _) = ui
                .allocate_exact_size(egui::vec2(ui.available_width(), 20.0), egui::Sense::hover());
            let (name_x, size_right, date_x) = columns_of(header);
            let painter = ui.painter();
            let font = egui::FontId::proportional(11.0);
            painter.text(
                egui::pos2(name_x, header.center().y),
                egui::Align2::LEFT_CENTER,
                tr(lang, Key::NameColumn),
                font.clone(),
                MUTED,
            );
            painter.text(
                egui::pos2(size_right, header.center().y),
                egui::Align2::RIGHT_CENTER,
                tr(lang, Key::SizeColumn),
                font.clone(),
                MUTED,
            );
            painter.text(
                egui::pos2(date_x, header.center().y),
                egui::Align2::LEFT_CENTER,
                tr(lang, Key::ChangedColumn),
                font,
                MUTED,
            );
            painter.hline(
                header.x_range(),
                header.bottom(),
                egui::Stroke::new(1.0_f32, Color32::from_rgb(36, 56, 100)),
            );

            egui::ScrollArea::vertical()
                .id_salt(id)
                .max_height(height)
                .min_scrolled_height(height)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if has_parent {
                        let response = table_row(ui, IconKind::Up, "..", "", "", false);
                        if response.double_clicked() {
                            result = Some(Row::Parent);
                        }
                    }
                    for (index, entry) in entries.iter().enumerate() {
                        let kind = if !entry.is_dir {
                            IconKind::File
                        } else if is_drive_root(entry) {
                            IconKind::Drive
                        } else {
                            IconKind::Folder
                        };
                        let size = if entry.is_dir {
                            String::new()
                        } else {
                            format_size(entry.size)
                        };
                        let response = table_row(
                            ui,
                            kind,
                            &entry.name,
                            &size,
                            &format_mtime(entry.mtime),
                            *selected == Some(index),
                        );
                        if response.clicked() {
                            *selected = Some(index);
                        }
                        if response.double_clicked() {
                            *selected = Some(index);
                            result = Some(Row::Open(index));
                        }
                    }
                    if entries.is_empty() && !has_parent {
                        ui.label(
                            RichText::new(tr(lang, Key::SelectDrive))
                                .size(12.0)
                                .color(MUTED),
                        );
                    }
                });
        });
    result
}

/// x positions for the name start, the size column's right edge and the date start.
fn columns_of(rect: egui::Rect) -> (f32, f32, f32) {
    let date_x = rect.right() - DATE_COL;
    let size_right = date_x - 14.0;
    (rect.left() + 26.0, size_right, date_x)
}

fn table_row(
    ui: &mut egui::Ui,
    kind: IconKind,
    name: &str,
    size: &str,
    date: &str,
    selected: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), ROW_HEIGHT),
        egui::Sense::click(),
    );
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if selected {
            painter.rect_filled(
                rect,
                egui::CornerRadius::same(4),
                Color32::from_rgb(48, 112, 224),
            );
        } else if response.hovered() {
            painter.rect_filled(
                rect,
                egui::CornerRadius::same(4),
                Color32::from_rgb(26, 44, 86),
            );
        }
        let icon = egui::Rect::from_center_size(
            egui::pos2(rect.left() + 13.0, rect.center().y),
            egui::vec2(16.0, 16.0),
        );
        draw_icon(painter, icon, kind);
        let (name_x, size_right, date_x) = columns_of(rect);
        let font = egui::FontId::proportional(13.0);
        let name_clip = egui::Rect::from_min_max(
            egui::pos2(name_x, rect.top()),
            egui::pos2(size_right - SIZE_COL, rect.bottom()),
        );
        painter.with_clip_rect(name_clip).text(
            egui::pos2(name_x, rect.center().y),
            egui::Align2::LEFT_CENTER,
            name,
            font,
            TEXT,
        );
        let small = egui::FontId::proportional(11.5);
        painter.text(
            egui::pos2(size_right, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            size,
            small.clone(),
            MUTED,
        );
        painter.text(
            egui::pos2(date_x, rect.center().y),
            egui::Align2::LEFT_CENTER,
            date,
            small,
            MUTED,
        );
    }
    response
}

/// Lists a folder of this PC the same way the host lists its own: folders
/// first, then files, by name. An empty path lists the drives.
fn list_local(dir: &str) -> Result<Vec<FileEntry>, String> {
    let dir = dir.trim();
    if dir.is_empty() {
        let mut drives = Vec::new();
        for letter in b'A'..=b'Z' {
            let root = format!("{}:\\", letter as char);
            if Path::new(&root).exists() {
                drives.push(FileEntry {
                    name: format!("{}:", letter as char),
                    path: root,
                    is_dir: true,
                    size: 0,
                    mtime: 0,
                });
            }
        }
        return Ok(drives);
    }
    // "C:" alone means the current folder of that drive; the root is meant.
    let dir = if dir.len() == 2 && dir.ends_with(':') {
        format!("{dir}\\")
    } else {
        dir.to_string()
    };
    let read = fs::read_dir(&dir).map_err(|e| e.to_string())?;
    let mut entries: Vec<FileEntry> = read
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('$') {
                return None;
            }
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            Some(FileEntry {
                name,
                path: entry.path().display().to_string(),
                is_dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
                mtime,
            })
        })
        .collect();
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

/// Unix seconds as local "YYYY-MM-DD HH:MM", blank when unknown.
fn format_mtime(secs: u64) -> String {
    if secs == 0 {
        return String::new();
    }
    chrono::DateTime::from_timestamp(secs as i64, 0)
        .map(|utc| {
            utc.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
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
        draw_icon(ui.painter(), rect, kind);
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn draw_icon(painter: &egui::Painter, rect: egui::Rect, kind: IconKind) {
    {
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
