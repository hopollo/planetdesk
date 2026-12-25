//! The desktop controller window: sidebar, device list, placeholders.
//!
//! The device list has two live sources: LAN discovery, and the account relay
//! that pushes this account's PCs. Neither polls: the relay re-sends the list on
//! every change, and a sign-in or rename wakes the subscription at once.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use eframe::egui;
use egui::{Align, Color32, CornerRadius, Layout, Margin, RichText, Stroke};
use tokio::sync::watch;

use planetdesk_account::account;
use planetdesk_core::discovery::{self, HostInfo};
use planetdesk_core::relay::{self, ClientMsg, ServerMsg};

use crate::assist::{AssistPanel, AssistRun};
use crate::autostart;
use crate::i18n::{fill, tr, Key, Lang};
use crate::session::{SessionView, ToolTab};
use crate::tray::{Event as TrayEvent, Tray};

// Palette taken from the logo: planet blues (#3070E0, #40A0FF, #2050C0) and
// the ice white of the ring, over a deep navy.
const ACCENT: Color32 = Color32::from_rgb(64, 160, 255);
const ACCENT_STRONG: Color32 = Color32::from_rgb(48, 112, 224);
const ACCENT_DIM: Color32 = Color32::from_rgb(28, 58, 128);
const SIDEBAR: Color32 = Color32::from_rgb(12, 20, 40);
const CARD: Color32 = Color32::from_rgb(18, 30, 58);
const BORDER: Color32 = Color32::from_rgb(36, 56, 100);
const TEXT: Color32 = Color32::from_rgb(236, 244, 255);
const MUTED: Color32 = Color32::from_rgb(140, 160, 200);
const GREEN: Color32 = Color32::from_rgb(88, 214, 141);
const GREY: Color32 = Color32::from_rgb(94, 102, 128);

const BACKGROUND: Color32 = Color32::from_rgb(8, 14, 30);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Devices,
    ThisDevice,
    Assistance,
    Settings,
    Session,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    Lan,
    Account,
}

struct DeviceCard {
    /// Stable per-machine id from the relay; empty for a LAN-only card, which
    /// therefore cannot be dialed from another network.
    id: String,
    /// Name the PC announces; nicknames are keyed by it.
    name: String,
    /// Local nickname if the user set one, else `name`.
    label: String,
    address: String,
    os: String,
    online: bool,
    here: bool,
    #[cfg_attr(not(test), allow(dead_code))]
    source: Source,
}

struct AccountData {
    email: String,
    devices: Vec<DeviceRow>,
    /// Non-fatal problem: signed in, but the list could not be fetched.
    error: Option<String>,
}

/// One PC of the signed-in account, as the relay remembers it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DeviceRow {
    /// What a dial targets: stable across restarts and address changes.
    id: String,
    name: String,
    os: String,
    /// LAN address the direct path may try first; may be empty or stale.
    address: String,
    online: bool,
}

enum AccountOutcome {
    SignedOut,
    Loaded(AccountData),
    /// The pushed list changed.
    Listed(Vec<DeviceRow>),
    /// The list link is down. Devices already on screen stay.
    Failed(String),
    SignInFailed(String),
}

enum WorkerMsg {
    Lan(Vec<HostInfo>),
    Account(AccountOutcome),
    Local(Result<planetdesk_ipc::Response, String>),
}

/// "This device" is backed by the service pipe, never by a direct read of the
/// service's files: the controller runs as the user and the service as SYSTEM.
#[derive(Default)]
struct LocalState {
    status: Option<planetdesk_ipc::Status>,
    busy: bool,
    error: Option<String>,
    checked: Option<Instant>,
    /// A silent background status poll is in flight. Unlike `busy` it leaves
    /// the controls enabled, so the page does not blink every poll.
    polling: bool,
    password_input: String,
    /// Set while the folder field has uncommitted text, so a status refresh
    /// cannot wipe what the user is typing.
    download_input: Option<String>,
    /// Uncommitted text of the "PC name" field.
    name_input: Option<String>,
}

pub struct PlanetDeskApp {
    lang: Lang,
    page: Page,
    tx: Sender<WorkerMsg>,
    rx: Receiver<WorkerMsg>,
    scanning: bool,
    account_busy: bool,
    signed_in_email: Option<String>,
    account_devices: Vec<DeviceRow>,
    account_error: Option<String>,
    lan_devices: Vec<HostInfo>,
    notice: Option<String>,
    assist: AssistPanel,
    session: Option<SessionView>,
    local: LocalState,
    close_to_tray: bool,
    tray: Option<Tray>,
    quitting: bool,
    /// Started from the Run key: stay in the tray until the user opens it,
    /// even if the windowing layer shows the window on its first frame.
    stay_hidden: bool,
    started: Instant,
    smoke: bool,
    /// Local nicknames for other PCs, never published.
    aliases: std::collections::HashMap<String, String>,
    /// Card being renamed: (announced name, text being typed).
    renaming: Option<(String, String)>,
}

impl PlanetDeskApp {
    pub fn new(cc: &eframe::CreationContext<'_>, minimized: bool, updated: bool) -> Self {
        apply_theme(&cc.egui_ctx);
        #[cfg(windows)]
        dark_title_bar(cc);
        let (tx, rx) = channel();
        let smoke = std::env::var_os("PLANETDESK_DESKTOP_SMOKE").is_some();
        let mut app = Self {
            lang: Lang::from_code(std::env::var("PD_LANGUAGE").unwrap_or_default().as_str())
                .unwrap_or_else(Lang::system),
            page: Page::Devices,
            tx,
            rx,
            scanning: false,
            account_busy: false,
            signed_in_email: account::load_session().map(|session| session.email),
            account_devices: Vec::new(),
            account_error: None,
            lan_devices: Vec::new(),
            notice: None,
            assist: AssistPanel::new(),
            session: None,
            local: LocalState::default(),
            close_to_tray: true,
            tray: None,
            quitting: false,
            stay_hidden: minimized,
            started: Instant::now(),
            smoke,
            aliases: crate::aliases::load(),
            renaming: None,
        };
        // Fetch this PC's announced name so the device list can hide it.
        app.refresh_local();
        if !smoke && std::env::var_os("PLANETDESK_DESKTOP_NO_TRAY").is_none() {
            app.tray = Tray::start();
            if let Some(tray) = app.tray.as_ref().filter(|_| updated) {
                tray.notify_updated(app.lang);
            }
            if let Some(tray) = app.tray.as_ref() {
                tray.watch_controller(app.lang);
            }
            crate::mark_ready();
            tracing::info!(tray = app.tray.is_some(), "controller window created");
            autostart::ensure_default();
        }
        app.scan_lan();
        app.refresh_account();
        // Smoke tests point this at a local host to exercise the real session
        // view without a mouse: PLANETDESK_DESKTOP_SESSION=<addr>.
        if let Ok(address) = std::env::var("PLANETDESK_DESKTOP_SESSION") {
            let address = address.trim().to_string();
            if !address.is_empty() {
                let name = std::env::var("PLANETDESK_DESKTOP_DEVICE").unwrap_or_default();
                // PLANETDESK_DESKTOP_TAB=files opens the file panel for UI checks.
                let tab = match std::env::var("PLANETDESK_DESKTOP_TAB").as_deref() {
                    Ok("files") => ToolTab::Files,
                    Ok("terminal") => ToolTab::Terminal,
                    _ => ToolTab::Desktop,
                };
                app.session = Some(SessionView::start_tool(
                    if name.trim().is_empty() {
                        address.clone()
                    } else {
                        name
                    },
                    address,
                    auth_token().as_deref(),
                    None,
                    tab,
                ));
                app.page = Page::Session;
            }
        }
        // An update wrote this before the other PC restarted: reopening the
        // same session is the whole point of updating in place.
        if app.session.is_none() && !smoke {
            if let Some(resume) = crate::update::read_resume() {
                tracing::info!(address = %resume.address, version = %resume.version, "resuming an updated session");
                app.session = Some(SessionView::start(
                    resume.name,
                    resume.address,
                    auth_token().as_deref(),
                ));
                app.page = Page::Session;
            }
        }
        app
    }

    fn scan_lan(&mut self) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("pd-lan-scan".into())
            .spawn(move || {
                let found = discovery::scan(Duration::from_millis(1200));
                let _ = tx.send(WorkerMsg::Lan(found));
            })
            .ok();
    }

    fn refresh_account(&mut self) {
        start_device_list(self.tx.clone());
        wake_device_list();
    }

    /// Sends one request to the service. Only one is in flight so a held key
    /// cannot queue a dozen pipe connections.
    fn request_local(&mut self, request: planetdesk_ipc::Request) {
        if self.local.busy {
            return;
        }
        self.local.busy = true;
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("pd-local-ipc".into())
            .spawn(move || {
                let result = planetdesk_ipc::request(&request).map_err(|e| format!("{e:#}"));
                let _ = tx.send(WorkerMsg::Local(result));
            })
            .ok();
    }

    fn refresh_local(&mut self) {
        self.request_local(planetdesk_ipc::Request::Status);
    }

    fn sign_in(&mut self) {
        if self.account_busy {
            return;
        }
        self.account_busy = true;
        self.notice = Some(tr(self.lang, Key::SigningIn).to_string());
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("pd-sign-in".into())
            .spawn(move || {
                let outcome = match account::sign_in_with_google() {
                    Ok(session) => {
                        let _ = account::save_session(&session);
                        AccountOutcome::Loaded(AccountData {
                            email: session.email,
                            devices: Vec::new(),
                            error: None,
                        })
                    }
                    Err(e) => AccountOutcome::SignInFailed(e.to_string()),
                };
                let _ = tx.send(WorkerMsg::Account(outcome));
                // The list thread follows the session file, so this subscribes
                // with the new token instead of waiting out a backoff.
                wake_device_list();
            })
            .ok();
    }

    fn sign_out(&mut self) {
        account::sign_out();
        self.signed_in_email = None;
        self.account_devices.clear();
        self.account_error = None;
        self.notice = None;
        // Drops the relay link, which is what makes this account's view empty.
        wake_device_list();
    }

    /// Opens a session on `card` and stops any previous session first. The
    /// initial tab lets the Files and Terminal buttons skip the desktop.
    fn open_session(&mut self, card: &DeviceCard, tab: ToolTab) {
        self.close_session();
        let clicked = std::time::Instant::now();
        let token = auth_token();
        let remote = remote_credentials(card);
        tracing::info!(
            ms = clicked.elapsed().as_millis() as u64,
            address = %card.address,
            "session requested, account token ready"
        );
        self.session = Some(SessionView::start_tool(
            card.label.clone(),
            card.address.clone(),
            token.as_deref(),
            remote,
            tab,
        ));
        self.page = Page::Session;
        self.notice = None;
    }

    /// Drops the session, which releases remote keys and removes the hotkey hook.
    fn close_session(&mut self) {
        self.session = None;
        // An assistance code is a one-shot credential: never let it ride into
        // a later LAN or account session.
        planetdesk_client::set_assist("", "");
    }

    /// Opens the desktop on a host addressed by its assistance ID.
    fn start_assisted(&mut self, run: AssistRun) {
        self.close_session();
        planetdesk_client::set_assist(&run.device_id, &run.code);
        self.session = Some(SessionView::start(run.name, run.address, None));
        self.page = Page::Session;
        self.notice = None;
    }

    fn poll_workers(&mut self) {
        while let Ok(message) = self.rx.try_recv() {
            match message {
                WorkerMsg::Lan(hosts) => {
                    self.lan_devices = hosts;
                    self.scanning = false;
                }
                WorkerMsg::Account(outcome) => {
                    self.account_busy = false;
                    match outcome {
                        AccountOutcome::SignedOut => {
                            self.signed_in_email = None;
                            self.account_devices.clear();
                            self.account_error = None;
                        }
                        AccountOutcome::Loaded(data) => {
                            self.signed_in_email = Some(data.email);
                            self.account_devices = data.devices;
                            self.account_error = data.error;
                            self.notice = None;
                        }
                        AccountOutcome::Listed(devices) => {
                            // A list only arrives for a signed-in account. If a
                            // passing read failure showed "signed out" earlier,
                            // this is where the window catches up.
                            if self.signed_in_email.is_none() {
                                self.signed_in_email =
                                    account::load_session().map(|session| session.email);
                            }
                            self.account_devices = devices;
                            self.account_error = None;
                        }
                        AccountOutcome::Failed(error) => {
                            // Keep the cards already on screen: a PC that just
                            // went offline is still worth showing, and the link
                            // reconnects on its own.
                            self.account_error = Some(error);
                        }
                        AccountOutcome::SignInFailed(error) => {
                            self.notice = Some(fill(tr(self.lang, Key::AccountError), &error));
                        }
                    }
                }
                WorkerMsg::Local(result) => {
                    self.local.busy = false;
                    self.local.polling = false;
                    match result {
                        Ok(planetdesk_ipc::Response::Status(status)) => {
                            self.close_to_tray = status.settings.close_to_tray;
                            self.local.status = Some(status);
                            self.local.error = None;
                            self.local.checked = Some(Instant::now());
                        }
                        Ok(planetdesk_ipc::Response::Ok) => {
                            // Every mutation is followed by a fresh snapshot so
                            // the page never shows an optimistic lie.
                            self.refresh_local();
                        }
                        Ok(planetdesk_ipc::Response::Error { message }) => {
                            self.local.error = Some(message);
                        }
                        Err(error) => {
                            self.local.error = Some(error);
                        }
                    }
                }
            }
        }
    }

    /// LAN hosts first, then account PCs that are not already on the LAN list.
    /// A PC seen both ways is one card, and discovery wins because its online
    /// flag is live rather than a heartbeat.
    fn cards(&self) -> Vec<DeviceCard> {
        let me = computer_name();
        // The name this PC announces may be a custom one set on its own page.
        let announced = self
            .local
            .status
            .as_ref()
            .map(|s| s.host_name.clone())
            .unwrap_or_default();
        let is_me = |name: &str| {
            name.eq_ignore_ascii_case(&me)
                || (!announced.is_empty() && name.eq_ignore_ascii_case(&announced))
        };
        let label = |name: &str| {
            self.aliases
                .get(&crate::aliases::key(name))
                .filter(|alias| !alias.trim().is_empty())
                .cloned()
                .unwrap_or_else(|| name.to_string())
        };
        let mut cards: Vec<DeviceCard> = self
            .lan_devices
            .iter()
            // This PC answers discovery too (loopback and its LAN IP); it has
            // its own page and must not be offered as a remote device.
            .filter(|host| !host.address.starts_with("127.") && !is_me(&host.name))
            // The list is the account's PCs only: discovery just supplies a
            // faster local route to one of them, never a stranger's PC.
            .filter(|host| {
                self.account_devices.iter().any(|device| {
                    (!device.address.is_empty() && device.address == host.address)
                        || device.name.eq_ignore_ascii_case(&host.name)
                })
            })
            .map(|host| DeviceCard {
                id: host.id.clone(),
                name: host.name.clone(),
                label: label(&host.name),
                address: host.address.clone(),
                os: host.os.clone(),
                online: true,
                here: false,
                source: Source::Lan,
            })
            .collect();
        // A host with several adapters answers once per interface: one card per PC.
        let mut names = std::collections::HashSet::new();
        cards.retain(|card| names.insert(card.name.to_lowercase()));

        for device in &self.account_devices {
            if is_me(&device.name) {
                continue;
            }
            let seen = cards.iter().any(|card| {
                (!device.address.is_empty() && card.address == device.address)
                    || card.name.eq_ignore_ascii_case(&device.name)
            });
            if seen {
                continue;
            }
            cards.push(DeviceCard {
                id: device.id.clone(),
                name: device.name.clone(),
                label: label(&device.name),
                address: device.address.clone(),
                os: device.os.clone(),
                online: device.online,
                here: false,
                source: Source::Account,
            });
        }

        cards.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
        });
        cards
    }

    fn sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("sidebar")
            .exact_width(218.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(SIDEBAR)
                    .inner_margin(Margin::same(16)),
            )
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr(self.lang, Key::AppName))
                            .size(19.0)
                            .strong(),
                    );
                });
                ui.add_space(24.0);

                nav_button(ui, self.lang, Key::Devices, &mut self.page, Page::Devices);
                nav_button(
                    ui,
                    self.lang,
                    Key::ThisDevice,
                    &mut self.page,
                    Page::ThisDevice,
                );
                nav_button(
                    ui,
                    self.lang,
                    Key::Assistance,
                    &mut self.page,
                    Page::Assistance,
                );
                nav_button(ui, self.lang, Key::Settings, &mut self.page, Page::Settings);

                // Leaving the session view ends the connection and its keyboard
                // capture; the Back button does the same from inside the view.
                if self.page != Page::Session {
                    self.close_session();
                }

                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    if let Some(email) = &self.signed_in_email {
                        ui.label(RichText::new(email).size(12.0).color(MUTED));
                        if ui
                            .add_sized(
                                [ui.available_width(), 28.0],
                                egui::Button::new(tr(self.lang, Key::SignOut)),
                            )
                            .clicked()
                        {
                            self.sign_out();
                        }
                    } else {
                        ui.label(
                            RichText::new(tr(self.lang, Key::NotSignedIn))
                                .size(12.0)
                                .color(MUTED),
                        );
                        if ui
                            .add_sized(
                                [ui.available_width(), 28.0],
                                egui::Button::new(tr(self.lang, Key::SignInGoogle)),
                            )
                            .clicked()
                        {
                            self.sign_in();
                        }
                    }
                    ui.add_space(6.0);
                    ui.separator();
                });
            });
    }

    fn devices_page(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(tr(self.lang, Key::Devices));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // The account list is live over the relay; this just forces a
                // fresh subscription instead of scanning the local network.
                if ui.button(tr(self.lang, Key::Refresh)).clicked() {
                    self.refresh_account();
                }
            });
        });

        if let Some(notice) = &self.notice {
            ui.add_space(6.0);
            notice_banner(ui, notice);
        }

        ui.add_space(10.0);
        // One list: the user wants his PCs, not which network found them.
        let cards = self.cards();
        if cards.is_empty() {
            hint(ui, tr(self.lang, Key::NoLanDevices));
        } else {
            for card in &cards {
                self.device_card(ui, card);
            }
        }

        ui.add_space(20.0);
        section(ui, tr(self.lang, Key::GetAndroidApp));
        ui.horizontal(|ui| {
            play_store_qr(ui, 132.0);
            ui.add_space(12.0);
            ui.vertical(|ui| {
                ui.add_space(8.0);
                hint(ui, tr(self.lang, Key::GetAndroidAppHint));
            });
        });

        // Sign-in lives in the header; only a failure is worth repeating here.
        if let Some(error) = &self.account_error {
            ui.add_space(16.0);
            ui.label(
                RichText::new(fill(tr(self.lang, Key::AccountError), error))
                    .size(12.0)
                    .color(Color32::from_rgb(240, 150, 150)),
            );
        }
    }

    fn device_card(&mut self, ui: &mut egui::Ui, card: &DeviceCard) {
        ui.add_space(6.0);
        egui::Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                    ui.painter().circle_filled(
                        rect.center(),
                        5.0,
                        if card.online { GREEN } else { GREY },
                    );
                    let editing = self
                        .renaming
                        .as_ref()
                        .is_some_and(|(name, _)| name == &card.name);
                    if editing {
                        let mut commit = None;
                        if let Some((_, text)) = self.renaming.as_mut() {
                            let field = ui.add(
                                egui::TextEdit::singleline(text)
                                    .desired_width(180.0)
                                    .hint_text(card.name.as_str()),
                            );
                            let enter =
                                field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            if enter || ui.button(tr(self.lang, Key::Save)).clicked() {
                                commit = Some(Some(text.trim().to_string()));
                            } else if ui.button(tr(self.lang, Key::Cancel)).clicked() {
                                commit = Some(None);
                            }
                        }
                        if let Some(result) = commit {
                            if let Some(text) = result {
                                let key = crate::aliases::key(&card.name);
                                if text.is_empty() || text == card.name {
                                    self.aliases.remove(&key);
                                } else {
                                    self.aliases.insert(key, text);
                                }
                                crate::aliases::save(&self.aliases);
                            }
                            self.renaming = None;
                        }
                    } else {
                        ui.label(RichText::new(&card.label).size(16.0).strong().color(TEXT));
                        if card.label != card.name {
                            ui.label(RichText::new(&card.name).size(11.0).color(MUTED));
                        }
                        if ui
                            .small_button("✏")
                            .on_hover_text(tr(self.lang, Key::RenameLocal))
                            .clicked()
                        {
                            self.renaming = Some((card.name.clone(), card.label.clone()));
                        }
                    }
                    if !card.os.is_empty() {
                        ui.label(RichText::new(&card.os).size(12.0).color(MUTED));
                    }
                    if card.here {
                        ui.label(
                            RichText::new(tr(self.lang, Key::ThisPc))
                                .size(11.0)
                                .color(ACCENT),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (label, color) = if card.online {
                            (tr(self.lang, Key::Online), GREEN)
                        } else {
                            (tr(self.lang, Key::Offline), MUTED)
                        };
                        ui.label(RichText::new(label).size(12.0).color(color));
                    });
                });
                if !card.address.is_empty() {
                    ui.add_space(2.0);
                    ui.label(RichText::new(&card.address).size(12.0).color(MUTED));
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    for key in [Key::AccessDesktop, Key::Files, Key::Terminal] {
                        let label = tr(self.lang, key);
                        let can_open =
                            card.online && (key != Key::AccessDesktop || !card.address.is_empty());
                        if ui.add_enabled(can_open, egui::Button::new(label)).clicked() {
                            let tab = match key {
                                Key::Files => ToolTab::Files,
                                Key::Terminal => ToolTab::Terminal,
                                _ => ToolTab::Desktop,
                            };
                            self.open_session(card, tab);
                        }
                    }
                });
            });
    }

    fn assistance_page(&mut self, ui: &mut egui::Ui) {
        if let Some(run) = self.assist.ui(ui, self.lang) {
            self.start_assisted(run);
        }
    }

    fn this_device_page(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(tr(self.lang, Key::ThisDevice));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(
                        !self.local.busy,
                        egui::Button::new(tr(self.lang, Key::RefreshStatus)),
                    )
                    .clicked()
                {
                    self.refresh_local();
                }
            });
        });

        if let Some(error) = &self.local.error {
            ui.add_space(6.0);
            notice_banner(ui, error);
        }

        let Some(status) = self.local.status.clone() else {
            ui.add_space(16.0);
            hint(ui, tr(self.lang, Key::ServiceUnreachable));
            ui.add_space(4.0);
            hint(ui, tr(self.lang, Key::ServiceHint));
            return;
        };

        ui.add_space(12.0);
        egui::Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(), 5.0, GREEN);
                    ui.label(
                        RichText::new(tr(self.lang, Key::ServiceRunning))
                            .size(15.0)
                            .strong(),
                    );
                });
                ui.add_space(8.0);
                // The PC name is what other devices see on the LAN and the
                // account; empty goes back to the Windows computer name.
                let mut name = self
                    .local
                    .name_input
                    .clone()
                    .unwrap_or_else(|| status.host_name.clone());
                let mut save_name = false;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr(self.lang, Key::HostName))
                            .size(13.0)
                            .color(MUTED),
                    );
                    let field = ui.add(
                        egui::TextEdit::singleline(&mut name)
                            .desired_width(220.0)
                            .hint_text(computer_name()),
                    );
                    if field.changed() {
                        self.local.name_input = Some(name.clone());
                    }
                    let dirty = self
                        .local
                        .name_input
                        .as_deref()
                        .is_some_and(|text| text.trim() != status.host_name);
                    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui
                        .add_enabled(
                            dirty && !self.local.busy,
                            egui::Button::new(tr(self.lang, Key::Save)),
                        )
                        .clicked()
                        || (enter && dirty)
                    {
                        save_name = true;
                    }
                });
                hint(ui, tr(self.lang, Key::PcNameHint));
                if save_name {
                    let text = self.local.name_input.take().unwrap_or_default();
                    let text = text.trim();
                    // Typing the Windows name back stores "use the default".
                    let value = if text.eq_ignore_ascii_case(&computer_name()) {
                        String::new()
                    } else {
                        text.to_string()
                    };
                    let patch = planetdesk_ipc::SettingsPatch {
                        device_name: Some(value),
                        ..Default::default()
                    };
                    self.request_local(planetdesk_ipc::Request::SetSettings { patch });
                }
                if !status.address.is_empty() {
                    info_row(ui, tr(self.lang, Key::HostAddress), &status.address);
                }
                if !status.version.is_empty() {
                    info_row(ui, tr(self.lang, Key::HostVersion), &status.version);
                }
            });

        ui.add_space(12.0);
        egui::Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(tr(self.lang, Key::HostAssist))
                        .size(15.0)
                        .strong(),
                );
                ui.add_space(6.0);
                info_row(ui, tr(self.lang, Key::AssistanceId), &status.device_id);
                if status.assist_active {
                    ui.label(
                        RichText::new(fill2(
                            tr(self.lang, Key::HostAssistCode),
                            &status.assist_code,
                            &status.assist_seconds.to_string(),
                        ))
                        .size(14.0)
                        .strong()
                        .color(ACCENT),
                    );
                    if ui
                        .add_enabled(
                            !self.local.busy,
                            egui::Button::new(tr(self.lang, Key::HostAssistStop)),
                        )
                        .clicked()
                    {
                        self.request_local(planetdesk_ipc::Request::StopCode);
                    }
                } else {
                    hint(ui, tr(self.lang, Key::HostAssistIdle));
                    if ui
                        .add_enabled(
                            !self.local.busy,
                            egui::Button::new(tr(self.lang, Key::HostAssistStart)),
                        )
                        .clicked()
                    {
                        self.request_local(planetdesk_ipc::Request::StartCode);
                    }
                }
            });

        ui.add_space(12.0);
        let mut settings = status.settings.clone();
        let mut patch = planetdesk_ipc::SettingsPatch::default();
        let mut password_input = std::mem::take(&mut self.local.password_input);
        let mut download_input = self.local.download_input.take();
        let mut download = download_input
            .clone()
            .unwrap_or_else(|| settings.download_dir.clone());
        let mut password_action: Option<Option<String>> = None;
        egui::Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(tr(self.lang, Key::HostSettings))
                        .size(15.0)
                        .strong(),
                );
                ui.add_space(6.0);
                if ui
                    .checkbox(
                        &mut settings.allow_remote_control,
                        tr(self.lang, Key::AllowRemoteControl),
                    )
                    .changed()
                {
                    patch.allow_remote_control = Some(settings.allow_remote_control);
                }
                if ui
                    .checkbox(
                        &mut settings.allow_file_transfer,
                        tr(self.lang, Key::AllowFileTransfer),
                    )
                    .changed()
                {
                    patch.allow_file_transfer = Some(settings.allow_file_transfer);
                }
                if ui
                    .checkbox(&mut settings.multi_viewer, tr(self.lang, Key::MultiViewer))
                    .changed()
                {
                    patch.multi_viewer = Some(settings.multi_viewer);
                }
                if ui
                    .checkbox(&mut settings.auto_lock, tr(self.lang, Key::AutoLock))
                    .changed()
                {
                    patch.auto_lock = Some(settings.auto_lock);
                }
                if ui
                    .checkbox(
                        &mut settings.allow_power_control,
                        tr(self.lang, Key::AllowPower),
                    )
                    .changed()
                {
                    patch.allow_power_control = Some(settings.allow_power_control);
                }
                if ui
                    .checkbox(
                        &mut settings.prevent_sleep,
                        tr(self.lang, Key::PreventSleep),
                    )
                    .changed()
                {
                    patch.prevent_sleep = Some(settings.prevent_sleep);
                }
                if ui
                    .checkbox(&mut settings.close_to_tray, tr(self.lang, Key::CloseToTray))
                    .changed()
                {
                    patch.close_to_tray = Some(settings.close_to_tray);
                }
                if ui
                    .checkbox(
                        &mut settings.allow_remote_boot,
                        tr(self.lang, Key::AllowRemoteBoot),
                    )
                    .changed()
                {
                    patch.allow_remote_boot = Some(settings.allow_remote_boot);
                }

                ui.add_space(8.0);
                ui.label(
                    RichText::new(tr(self.lang, Key::DownloadDir))
                        .size(12.0)
                        .color(MUTED),
                );
                let response =
                    ui.add(egui::TextEdit::singleline(&mut download).desired_width(f32::INFINITY));
                if response.changed() {
                    download_input = Some(download.clone());
                }
                if response.lost_focus() {
                    if download != settings.download_dir {
                        patch.download_dir = Some(download.clone());
                    }
                    download_input = None;
                }

                ui.add_space(12.0);
                ui.label(
                    RichText::new(tr(self.lang, Key::Password))
                        .size(12.0)
                        .color(MUTED),
                );
                ui.horizontal(|ui| {
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut password_input)
                            .password(true)
                            .hint_text(if settings.has_password {
                                "••••••••"
                            } else {
                                ""
                            }),
                    );
                    let submit = edit.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        && !password_input.is_empty();
                    if (ui
                        .add_enabled(
                            !self.local.busy,
                            egui::Button::new(tr(self.lang, Key::SetPassword)),
                        )
                        .clicked()
                        || submit)
                        && !password_input.is_empty()
                    {
                        password_action = Some(Some(password_input.clone()));
                        password_input.clear();
                    }
                    if settings.has_password
                        && ui
                            .add_enabled(
                                !self.local.busy,
                                egui::Button::new(tr(self.lang, Key::RemovePassword)),
                            )
                            .clicked()
                    {
                        password_action = Some(None);
                        password_input.clear();
                    }
                });
            });
        self.local.password_input = password_input;
        self.local.download_input = download_input;
        if !patch.is_empty() {
            if let Some(current) = self.local.status.as_mut() {
                current.settings = settings;
            }
            self.request_local(planetdesk_ipc::Request::SetSettings { patch });
        }
        if let Some(password) = password_action {
            self.request_local(planetdesk_ipc::Request::SetPassword { password });
        }
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        ui.heading(tr(self.lang, Key::SettingsHeading));
        ui.add_space(4.0);
        ui.label(
            RichText::new(tr(self.lang, Key::SettingsBody))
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
                    RichText::new(tr(self.lang, Key::Language))
                        .size(13.0)
                        .strong(),
                );
                ui.add_space(6.0);
                ui.radio_value(&mut self.lang, Lang::En, tr(Lang::En, Key::LanguageEnglish));
                ui.radio_value(&mut self.lang, Lang::Fr, tr(Lang::Fr, Key::LanguageFrench));
            });

        ui.add_space(12.0);
        egui::Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(tr(self.lang, Key::Appearance))
                        .size(12.0)
                        .color(MUTED),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(), 5.0, GREEN);
                    ui.label(tr(self.lang, Key::DarkTheme));
                });
                ui.add_space(8.0);
                let mut autostart = autostart::enabled();
                if ui
                    .checkbox(&mut autostart, tr(self.lang, Key::StartWithWindows))
                    .changed()
                {
                    autostart::toggle();
                }
            });

        ui.add_space(12.0);
        let (current_mode, update) = match self.local.status.as_ref() {
            Some(status) => (
                if status.settings.update_mode.is_empty() {
                    "auto".to_string()
                } else {
                    status.settings.update_mode.clone()
                },
                Some(status.update.clone()),
            ),
            None => ("auto".to_string(), None),
        };
        let mut selected = current_mode.as_str();
        let mut mode_changed = false;
        egui::Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Updates")
                        .size(13.0)
                        .strong(),
                );
                ui.add_space(6.0);
                ui.radio_value(
                    &mut selected,
                    "auto",
                    "Automatic (install when no controller session is active)",
                );
                ui.radio_value(&mut selected, "notify", "Notify me (download only)");
                ui.radio_value(&mut selected, "off", "Off");
                mode_changed = selected != current_mode.as_str();
                ui.add_space(8.0);
                match &update {
                    Some(update) => {
                        let color = if update.state == "error" { ACCENT } else { MUTED };
                        ui.label(
                            RichText::new(update_status_text(update))
                                .size(12.0)
                                .color(color),
                        );
                        if update.state == "downloading" {
                            ui.add(
                                egui::ProgressBar::new(update.percent as f32 / 100.0)
                                    .show_percentage(),
                            );
                        }
                    }
                    None => {
                        ui.label(
                            RichText::new("Service not reachable")
                                .size(12.0)
                                .color(MUTED),
                        );
                    }
                }
            });
        if mode_changed {
            let mode = selected.to_string();
            if let Some(status) = self.local.status.as_mut() {
                status.settings.update_mode = mode.clone();
            }
            self.request_local(planetdesk_ipc::Request::SetSettings {
                patch: planetdesk_ipc::SettingsPatch {
                    update_mode: Some(mode),
                    ..Default::default()
                },
            });
        }

        ui.add_space(18.0);
        ui.label(
            RichText::new(fill(tr(self.lang, Key::Version), env!("CARGO_PKG_VERSION")))
                .size(11.0)
                .color(MUTED),
        );
    }
}

impl eframe::App for PlanetDeskApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_workers();

        let mut tray_events = Vec::new();
        if let Some(tray) = &self.tray {
            while let Some(event) = tray.poll() {
                tray_events.push(event);
            }
        }
        for event in tray_events {
            match event {
                TrayEvent::Open => {
                    self.stay_hidden = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayEvent::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        // Started in the tray: stay hidden until the user opens it from the
        // tray (or a second launch asks to show). A time limit here let a
        // slow first frame at logon (> 5 s) leave the window open. Without a
        // tray icon there is no way back, so show it then.
        if self.stay_hidden {
            if self.tray.is_some() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            } else {
                self.stay_hidden = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
        }

        if matches!(self.page, Page::ThisDevice | Page::Settings)
            && !self.local.busy
            && !self.local.polling
            && self
                .local
                .checked
                .is_none_or(|at| at.elapsed() > Duration::from_secs(2))
        {
            self.local.polling = true;
            let tx = self.tx.clone();
            std::thread::Builder::new()
                .name("pd-local-poll".into())
                .spawn(move || {
                    let result = planetdesk_ipc::request(&planetdesk_ipc::Request::Status)
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(WorkerMsg::Local(result));
                })
                .ok();
        }

        let session_page = self.page == Page::Session;
        let fullscreen = session_page && self.session.as_ref().is_some_and(|s| s.fullscreen());
        if !fullscreen {
            self.sidebar(ctx);
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(if fullscreen {
                        egui::Color32::BLACK
                    } else {
                        BACKGROUND
                    })
                    .inner_margin(Margin::same(if fullscreen {
                        0
                    } else if session_page {
                        12
                    } else {
                        22
                    })),
            )
            .show(ctx, |ui| match self.page {
                Page::Devices => self.devices_page(ui),
                Page::ThisDevice => self.this_device_page(ui),
                Page::Assistance => self.assistance_page(ui),
                Page::Settings => self.settings_page(ui),
                Page::Session => {
                    let mut back = false;
                    if let Some(session) = &mut self.session {
                        back = session.ui(ui, self.lang);
                    }
                    if back || self.session.is_none() {
                        crate::update::clear_resume();
                        self.close_session();
                        self.page = Page::Devices;
                    }
                }
            });

        if self.scanning || self.account_busy {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        // The tray thread has no way to wake egui, so a hidden or visible
        // controller polls it a few times a second. That is cheap and keeps a
        // click responsive even when no animation is running.
        if self.tray.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        if matches!(self.page, Page::ThisDevice | Page::Settings) {
            ctx.request_repaint_after(Duration::from_millis(500));
        }

        // Closing the X keeps the tray alive, matching the host setting. Quit
        // from the tray sets `quitting` first.
        if ctx.input(|i| i.viewport().close_requested())
            && !self.quitting
            && self.close_to_tray
            && self.tray.is_some()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }

        // Automated smoke test: prove the window and the first frame exist, then
        // close without needing someone to click the X. Kept repainting on
        // purpose: without input egui would otherwise sleep and never reach the
        // close command.
        if self.smoke {
            // PLANETDESK_DESKTOP_SMOKE=<ms> keeps the window up longer for screenshots.
            let keep = std::env::var("PLANETDESK_DESKTOP_SMOKE")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|ms| *ms > 1)
                .unwrap_or(1500);
            if self.started.elapsed() > Duration::from_millis(keep) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
    }
}

fn nav_button(ui: &mut egui::Ui, lang: Lang, key: Key, page: &mut Page, target: Page) {
    let selected = *page == target;
    let text = RichText::new(tr(lang, key))
        .size(15.0)
        .color(if selected { TEXT } else { MUTED });
    let button = egui::Button::new(text)
        .fill(if selected {
            ACCENT_DIM
        } else {
            Color32::TRANSPARENT
        })
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(8));
    if ui.add_sized([ui.available_width(), 36.0], button).clicked() {
        *page = target;
    }
    ui.add_space(4.0);
}

fn section(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(11.0).color(MUTED).strong());
    ui.add_space(2.0);
}

fn update_status_text(update: &planetdesk_ipc::UpdateView) -> String {
    match update.state.as_str() {
        "checking" => "Checking for updates...".to_string(),
        "downloading" => {
            if update.version.is_empty() {
                format!("Downloading update... {}%", update.percent)
            } else {
                format!(
                    "Downloading update {}... {}%",
                    update.version, update.percent
                )
            }
        }
        "ready" => {
            if update.version.is_empty() {
                "Update ready".to_string()
            } else {
                format!("Update {} ready", update.version)
            }
        }
        "installing" => {
            if update.version.is_empty() {
                "Installing update...".to_string()
            } else {
                format!("Installing update {}...", update.version)
            }
        }
        "error" => {
            if update.message.is_empty() {
                "Update failed".to_string()
            } else {
                format!("Update failed: {}", update.message)
            }
        }
        _ => "Up to date".to_string(),
    }
}

/// Google Play page of the Android app (package `com.hopollo.planetdesk`).
const PLAY_STORE_URL: &str = "https://play.google.com/store/apps/details?id=com.hopollo.planetdesk";

/// Draws the Play Store link as a QR code: dark modules on a white quiet zone
/// so phone cameras read it on the dark theme.
fn play_store_qr(ui: &mut egui::Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    let Ok(code) = qrcode::QrCode::new(PLAY_STORE_URL) else {
        return;
    };
    let width = code.width();
    let quiet = 2;
    let module = size / (width + 2 * quiet) as f32;
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(8), Color32::WHITE);
    for y in 0..width {
        for x in 0..width {
            if code[(x, y)] == qrcode::Color::Dark {
                let min =
                    rect.min + egui::vec2((x + quiet) as f32 * module, (y + quiet) as f32 * module);
                painter.rect_filled(
                    egui::Rect::from_min_size(min, egui::vec2(module + 0.5, module + 0.5)),
                    CornerRadius::ZERO,
                    Color32::BLACK,
                );
            }
        }
    }
}

fn hint(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(13.0).color(MUTED));
}

fn info_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.0).color(MUTED));
        ui.label(RichText::new(value).size(13.0).color(TEXT));
    });
}

/// Fills two placeholders, left to right.
fn fill2(template: &str, first: &str, second: &str) -> String {
    let once = template.replacen("{}", first, 1);
    once.replacen("{}", second, 1)
}

fn notice_banner(ui: &mut egui::Ui, text: &str) {
    egui::Frame::new()
        .fill(ACCENT_DIM)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(13.0).color(TEXT));
        });
}

/// Dark Windows title bar so the frame matches the app on a light system theme.
#[cfg(windows)]
fn dark_title_bar(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
    let Ok(handle) = cc.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(h) = handle.as_raw() else {
        return;
    };
    let on: i32 = 1;
    unsafe {
        let _ = DwmSetWindowAttribute(
            HWND(h.hwnd.get() as *mut _),
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &on as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

fn apply_theme(ctx: &egui::Context) {
    // The app is dark only. Without forcing the theme, a light Windows theme
    // made egui use its light widgets (white buttons, grey headings).
    ctx.set_theme(egui::Theme::Dark);
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = CARD;
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.extreme_bg_color = Color32::from_rgb(8, 14, 30);
    visuals.faint_bg_color = Color32::from_rgb(22, 36, 68);
    visuals.override_text_color = Some(TEXT);
    visuals.widgets.noninteractive.bg_fill = CARD;
    visuals.widgets.noninteractive.weak_bg_fill = CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, MUTED);
    for (w, fill) in [
        (&mut visuals.widgets.inactive, Color32::from_rgb(26, 44, 86)),
        (&mut visuals.widgets.hovered, Color32::from_rgb(36, 64, 126)),
        (&mut visuals.widgets.active, ACCENT_STRONG),
        (&mut visuals.widgets.open, Color32::from_rgb(26, 44, 86)),
    ] {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = Stroke::new(1.0_f32, BORDER);
        w.fg_stroke = Stroke::new(1.0_f32, TEXT);
    }
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.selection.bg_fill = ACCENT_STRONG;
    visuals.selection.stroke = Stroke::new(1.0_f32, TEXT);
    visuals.hyperlink_color = ACCENT;
    ctx.set_visuals_of(egui::Theme::Dark, visuals);

    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
    });
}

/// Wakes the list thread: a sign-in, a sign-out or a rename makes its current
/// link wrong, so it drops that link and re-reads the session at once.
fn wake_device_list() {
    device_epoch().send_modify(|value| *value = value.wrapping_add(1));
}

/// A counter rather than a one-shot signal: a plain notification would be
/// consumed by the backoff wait while a subscription it should have cancelled
/// is still open, and a signed-out link would keep pushing the old account's
/// devices. Every change is a new epoch, so both waits notice.
fn device_epoch() -> &'static watch::Sender<u64> {
    static EPOCH: OnceLock<watch::Sender<u64>> = OnceLock::new();
    EPOCH.get_or_init(|| watch::channel(0).0)
}

/// Starts the push-only account list, once per process. The relay re-sends the
/// list on every change, so the window needs neither a timer nor a poll.
fn start_device_list(tx: Sender<WorkerMsg>) {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    std::thread::Builder::new()
        .name("pd-devices".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    tracing::warn!(error = %e, "device list cannot start a runtime");
                    return;
                }
            };
            rt.block_on(device_list(tx));
        })
        .ok();
}

const DEVICE_RETRY_MIN: Duration = Duration::from_secs(2);
const DEVICE_RETRY_MAX: Duration = Duration::from_secs(60);
const DEVICE_IDLE_WAIT: Duration = Duration::from_secs(60);
const DEVICE_AUTH_TIMEOUT: Duration = Duration::from_secs(20);

async fn device_list(tx: Sender<WorkerMsg>) {
    let mut backoff = DEVICE_RETRY_MIN;
    let mut epoch = device_epoch().subscribe();
    loop {
        let wait = match subscribe_devices(&tx, &mut epoch).await {
            Ok(Devices::Idle) => {
                backoff = DEVICE_RETRY_MIN;
                DEVICE_IDLE_WAIT
            }
            Ok(Devices::Closed) => {
                backoff = DEVICE_RETRY_MIN;
                DEVICE_RETRY_MIN
            }
            Err(e) => {
                tracing::debug!(error = %e, "device list link lost");
                let _ = tx.send(WorkerMsg::Account(AccountOutcome::Failed(format!("{e:#}"))));
                let wait = backoff;
                backoff = (backoff * 2).min(DEVICE_RETRY_MAX);
                wait
            }
        };
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = epoch.changed() => {}
        }
    }
}

enum Devices {
    /// Signed out, or no relay configured: nothing to do until something changes.
    Idle,
    /// The relay closed a healthy link.
    Closed,
}

/// One subscription: auth, subscribe, then every pushed list until the link
/// ends. Nothing is fetched here, so a PC that never changes costs no traffic.
async fn subscribe_devices(
    tx: &Sender<WorkerMsg>,
    epoch: &mut watch::Receiver<u64>,
) -> anyhow::Result<Devices> {
    let Some(session) = stored_session()? else {
        let _ = tx.send(WorkerMsg::Account(AccountOutcome::SignedOut));
        return Ok(Devices::Idle);
    };
    let Some(addr) = relay::configured_address() else {
        return Ok(Devices::Idle);
    };

    let mut conn = relay::connect(&addr).await?;
    let sender = conn.sender();
    sender.send(ClientMsg::Auth {
        id_token: session.id_token,
    })?;
    match tokio::time::timeout(DEVICE_AUTH_TIMEOUT, conn.recv()).await {
        Ok(Some(ServerMsg::Authed { .. })) => {}
        Ok(Some(ServerMsg::Error { message })) => {
            anyhow::bail!("the relay refused this account: {message}")
        }
        Ok(Some(other)) => anyhow::bail!("unexpected relay reply to sign-in: {other:?}"),
        Ok(None) => anyhow::bail!("the relay closed the connection during sign-in"),
        Err(_) => anyhow::bail!("the relay did not answer sign-in in time"),
    }
    sender.send(ClientMsg::Subscribe)?;

    loop {
        let msg = tokio::select! {
            // A wake means this link belongs to a stale session; drop it.
            _ = epoch.changed() => return Ok(Devices::Closed),
            msg = conn.recv() => msg,
        };
        match msg {
            Some(ServerMsg::Devices { list }) => {
                let rows = list
                    .into_iter()
                    .map(|entry| DeviceRow {
                        id: entry.info.id,
                        name: entry.info.name,
                        os: entry.info.os,
                        address: entry.info.address,
                        online: entry.online,
                    })
                    .collect();
                let _ = tx.send(WorkerMsg::Account(AccountOutcome::Listed(rows)));
            }
            Some(ServerMsg::Error { message }) => anyhow::bail!("relay error: {message}"),
            Some(other) => tracing::debug!(?other, "unexpected relay message"),
            None => return Ok(Devices::Closed),
        }
    }
}

/// The stored session with a usable token. A refresh failure is an error: the
/// relay would refuse the stale token and the reason would be less clear.
fn stored_session() -> anyhow::Result<Option<account::Session>> {
    let Some(mut session) = account::load_session() else {
        return Ok(None);
    };
    if session.expired() {
        session = account::refresh_session(&session)?;
        let _ = account::save_session(&session);
    }
    Ok(Some(session))
}

/// The Firebase ID token the host checks before it accepts a controller.
/// Refreshes it when the stored copy is about to expire; a failed refresh
/// leaves the old token in place so the host can report the real reason.
fn auth_token() -> Option<String> {
    let mut session = account::load_session()?;
    if session.expired() {
        if let Ok(fresh) = account::refresh_session(&session) {
            let _ = account::save_session(&fresh);
            session = fresh;
        }
    }
    Some(session.id_token)
}

/// Lets a session leave the LAN: when the direct path fails the client signals
/// the host through the relay and opens a WebRTC channel, so a PC on another
/// network is reachable.
///
/// `None` for a LAN-only card: it has no device id, so the relay has nothing to
/// dial and the direct path is all there is.
fn remote_credentials(card: &DeviceCard) -> Option<planetdesk_client::RemoteCredentials> {
    if card.id.trim().is_empty() {
        return None;
    }
    let token = auth_token()?;
    let session = account::load_session()?;
    Some(planetdesk_client::RemoteCredentials {
        uid: session.uid,
        device_id: card.id.clone(),
        id_token: token,
    })
}

fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lan(name: &str, address: &str) -> HostInfo {
        HostInfo {
            name: name.into(),
            address: address.into(),
            width: 1920,
            height: 1080,
            os: "windows".into(),
            id: String::new(),
        }
    }

    fn row(id: &str, name: &str, address: &str, online: bool) -> DeviceRow {
        DeviceRow {
            id: id.into(),
            name: name.into(),
            os: "windows".into(),
            address: address.into(),
            online,
        }
    }

    fn app_for_test() -> PlanetDeskApp {
        let (tx, rx) = channel();
        PlanetDeskApp {
            stay_hidden: false,
            lang: Lang::En,
            page: Page::Devices,
            tx,
            rx,
            scanning: false,
            account_busy: false,
            signed_in_email: None,
            account_devices: Vec::new(),
            account_error: None,
            lan_devices: Vec::new(),
            notice: None,
            assist: AssistPanel::new(),
            session: None,
            local: LocalState::default(),
            close_to_tray: true,
            tray: None,
            quitting: false,
            started: Instant::now(),
            smoke: false,
            aliases: Default::default(),
            renaming: None,
        }
    }

    #[test]
    fn lan_and_account_pcs_are_merged_into_one_card() {
        let mut app = app_for_test();
        app.lan_devices = vec![lan("Studio", "10.0.0.5:47820")];
        app.account_devices = vec![
            row("123456789", "Studio", "10.0.0.5:47820", false),
            row("987654321", "Laptop", "10.0.0.9:47820", true),
        ];
        let cards = app.cards();
        assert_eq!(cards.len(), 2);
        assert_eq!(cards.iter().filter(|c| c.name == "Studio").count(), 1);
        // Discovery wins for a PC that is on this network right now.
        let studio = cards.iter().find(|c| c.name == "Studio").unwrap();
        assert_eq!(studio.source, Source::Lan);
        assert!(studio.online);
    }

    #[test]
    fn this_pc_is_not_offered_back_to_the_user() {
        let mut app = app_for_test();
        let me = computer_name();
        app.account_devices = vec![row("123456789", &me, "10.0.0.2:47820", true)];
        assert!(app.cards().is_empty());
    }

    #[test]
    fn pc_not_on_the_account_is_not_listed() {
        let mut app = app_for_test();
        app.lan_devices = vec![lan("Studio", "10.0.0.5:47820")];
        assert!(app.cards().is_empty());
    }

    #[test]
    fn update_status_text_covers_progress_and_errors() {
        let updating = planetdesk_ipc::UpdateView {
            state: "downloading".into(),
            version: "0.2.0".into(),
            percent: 42,
            message: String::new(),
        };
        assert_eq!(
            update_status_text(&updating),
            "Downloading update 0.2.0... 42%"
        );
        let failed = planetdesk_ipc::UpdateView {
            state: "error".into(),
            message: "hash mismatch".into(),
            ..Default::default()
        };
        assert_eq!(update_status_text(&failed), "Update failed: hash mismatch");
        assert_eq!(
            update_status_text(&planetdesk_ipc::UpdateView::default()),
            "Up to date"
        );
    }
}
