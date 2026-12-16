//! The remote desktop view.
//!
//! The client thread owns the network session; this module only draws the
//! newest frame, letterboxes it and turns egui events into protocol input.
//! Closing the view stops the session and releases every key and button.

mod clipsync;
mod tools;

use std::collections::BTreeSet;
use std::time::Duration;

use eframe::egui;
use egui::{
    Align, Color32, CornerRadius, CursorIcon, Layout, Pos2, Rect, RichText, Sense, TextureHandle,
    TextureOptions, UiBuilder, Vec2,
};
use planetdesk_client::{hotkeys, Client, Frame};

use crate::i18n::{fill, tr, Key, Lang};
use crate::input;
use crate::update as updater;
pub use tools::ToolTab;
use tools::Tools;

const TEXT: Color32 = Color32::from_rgb(236, 244, 255);
const MUTED: Color32 = Color32::from_rgb(140, 160, 200);
const RED: Color32 = Color32::from_rgb(240, 130, 130);
const GOLD: Color32 = Color32::from_rgb(255, 183, 77);

/// What the client thread has for this frame. The frame is taken out of the
/// shared slot so its pixel buffer can become a texture without a second copy.
struct Snapshot {
    connected: bool,
    replaced: bool,
    updating: bool,
    view_only: bool,
    handed_over: bool,
    control_pending: bool,
    control_request_id: u64,
    control_request: String,
    control_message: String,
    host_version: String,
    can_self_update: bool,
    update_offer: Option<planetdesk_client::UpdateOffer>,
    update_error: Option<String>,
    error: Option<String>,
    frames: u64,
    fps: f32,
    rtt_ms: f32,
    width: u32,
    height: u32,
    frame: Option<std::sync::Arc<Frame>>,
}

pub struct SessionView {
    name: String,
    address: String,
    /// What the session was opened with, so an update can reconnect with the
    /// same account credentials.
    auth_token: Option<String>,
    remote: Option<planetdesk_client::RemoteCredentials>,
    client: Client,
    texture: Option<TextureHandle>,
    texture_size: [usize; 2],
    picture: Vec2,
    keys_down: BTreeSet<u32>,
    modifiers: [bool; 3],
    last_buttons: u32,
    last_pointer: Option<(f32, f32, u32)>,
    hotkeys: bool,
    shutdown: bool,
    tools: Tools,
    /// The picture fills the whole screen, no header or sidebar.
    fullscreen: bool,
    /// A short-lived hint toast (how to leave full screen / game mode).
    tip: Option<(std::time::Instant, Key)>,
    /// The mouse is captured and sent as raw motion, for games.
    game: bool,
    pads: crate::gamepad::Gamepads,
    clip: clipsync::ClipSync,
    /// Offer waiting for the user's answer.
    update_prompt: Option<updater::Plan>,
    /// An update is running: overlay, retry loop, then toast or error.
    update_run: Option<UpdateRun>,
    /// Small confirmation shown after the peer came back on the new version.
    updated_toast: Option<(std::time::Instant, String)>,
}

struct UpdateRun {
    /// Set by the worker once the installer is uploaded and the host was told
    /// to run it. Reconnecting before that drops the session mid-upload.
    sent: std::sync::Arc<std::sync::atomic::AtomicBool>,
    plan: updater::Plan,
    started: std::time::Instant,
    last_attempt: Option<std::time::Instant>,
    error: Option<String>,
}

impl SessionView {
    pub fn start(name: String, address: String, auth_token: Option<&str>) -> Self {
        Self::start_tool(name, address, auth_token, None, ToolTab::Desktop)
    }

    /// Starts a session and opens one of the session tools right away. The
    /// device card uses this so "Files" and "Terminal" skip the desktop.
    pub fn start_tool(
        name: String,
        address: String,
        auth_token: Option<&str>,
        remote: Option<planetdesk_client::RemoteCredentials>,
        tab: ToolTab,
    ) -> Self {
        // The client reads the token once, when it builds the Hello. The host
        // refuses any controller that cannot prove it is on its account.
        planetdesk_client::set_auth_token(auth_token.unwrap_or(""));
        // The Hello carries this controller's own name, never the target's:
        // the host shows it as "X is in control".
        let own = std::env::var("COMPUTERNAME").unwrap_or_default();
        planetdesk_client::set_client_name(&own);
        planetdesk_client::set_local_cursor(true);
        crate::audio::Player::start_once();
        let client = Client::start_with_remote(address.clone(), remote.clone());
        let hotkeys = hotkeys::start();
        Self {
            name,
            address,
            auth_token: auth_token.map(str::to_string),
            remote,
            client,
            texture: None,
            texture_size: [0; 2],
            picture: Vec2::ZERO,
            keys_down: BTreeSet::new(),
            modifiers: [false; 3],
            last_buttons: 0,
            last_pointer: None,
            hotkeys,
            shutdown: false,
            tools: Tools::new(tab),
            fullscreen: false,
            tip: None,
            game: false,
            pads: Default::default(),
            clip: Default::default(),
            update_prompt: None,
            update_run: None,
            updated_toast: None,
        }
    }

    /// True while the session covers the screen; the app then hides its sidebar.
    pub fn fullscreen(&self) -> bool {
        self.fullscreen
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        if self.fullscreen != on {
            self.fullscreen = on;
            if on {
                self.tip = Some((std::time::Instant::now(), Key::SessionFullscreenTip));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
        }
        if on {
            self.tools.tab = ToolTab::Desktop;
        }
    }

    /// Game mode hides and confines the local pointer and streams raw mouse
    /// motion, so mouse-look games turn instead of hitting the screen edge.
    fn set_game(&mut self, ctx: &egui::Context, on: bool) {
        if self.game == on {
            return;
        }
        self.game = on;
        if on {
            self.tip = Some((std::time::Instant::now(), Key::SessionGameTip));
        }
        let grab = if on {
            egui::CursorGrab::Confined
        } else {
            egui::CursorGrab::None
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(grab));
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorVisible(!on));
        if on {
            self.tools.tab = ToolTab::Desktop;
        }
    }

    /// F11 and Ctrl+Alt+G stay local: they are consumed before keys are
    /// forwarded to the host.
    fn shortcuts(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let (f11, g) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, egui::Key::F11),
                i.consume_key(egui::Modifiers::CTRL | egui::Modifiers::ALT, egui::Key::G),
            )
        });
        if f11 {
            self.set_fullscreen(&ctx, !self.fullscreen);
        }
        if g {
            self.set_game(&ctx, !self.game);
        }
    }

    /// Draws the header, the picture and the footer. Returns true when the user
    /// asked to go back; the caller drops the view right after.
    pub fn ui(&mut self, ui: &mut egui::Ui, lang: Lang) -> bool {
        let snapshot = self.snapshot();
        self.shortcuts(ui);
        let ctx = ui.ctx().clone();
        self.update_ui(&ctx, &snapshot, lang);
        let focused = ui.input(|i| i.focused);
        // Alt+Tab away must give the mouse back.
        if !focused {
            self.set_game(&ctx, false);
        }
        let desktop = self.tools.tab == ToolTab::Desktop;
        if !focused || !desktop {
            self.release_all();
        }
        if snapshot.connected {
            self.clip.tick(&self.client, focused);
        }
        if snapshot.connected && focused {
            for (slot, buttons, lt, rt, lx, ly, rx, ry) in self.pads.poll() {
                self.client.gamepad(slot, buttons, lt, rt, lx, ly, rx, ry);
            }
        }
        if self.fullscreen && desktop {
            self.poll_hotkeys(snapshot.connected);
            if snapshot.connected {
                self.sync_modifiers(ui);
                self.handle_events(ui);
            }
            self.picture_ui(ui, lang, &snapshot);
            if !self.game {
                self.exit_fullscreen_strip(ui, lang);
            }
            ui.ctx().request_repaint_after(Duration::from_millis(16));
            return false;
        }
        self.poll_hotkeys(snapshot.connected && desktop);
        if snapshot.connected && desktop {
            self.sync_modifiers(ui);
            self.handle_events(ui);
        }

        let mut back = false;
        ui.horizontal(|ui| {
            let label = format!("← {}", tr(lang, Key::SessionBack));
            if ui
                .add(egui::Button::new(label).corner_radius(CornerRadius::same(8)))
                .clicked()
            {
                back = true;
            }
            ui.add_space(4.0);
            ui.label(RichText::new(&self.name).size(17.0).strong().color(TEXT));
            ui.label(RichText::new(&self.address).size(12.0).color(MUTED));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .button("🗖")
                    .on_hover_text(tr(lang, Key::SessionFullscreen))
                    .clicked()
                {
                    self.set_fullscreen(&ctx, true);
                }
                if ui
                    .selectable_label(self.game, "🎮")
                    .on_hover_text(tr(lang, Key::SessionGameMode))
                    .clicked()
                {
                    self.set_game(&ctx, !self.game);
                }
                self.status(ui, lang, &snapshot);
            });
        });
        if back {
            self.set_game(&ctx, false);
            self.set_fullscreen(&ctx, false);
        }
        ui.add_space(8.0);

        self.tools.tab_bar(ui, lang);
        ui.add_space(6.0);
        self.tools.poll(&self.client, lang);
        // Files dragged from Explorer onto the session window are copied to
        // the host.
        let dropped: Vec<std::path::PathBuf> = ui
            .ctx()
            .input(|i| i.raw.dropped_files.clone())
            .into_iter()
            .filter_map(|file| file.path)
            .collect();
        if !dropped.is_empty() {
            self.tools.drop_files(&self.client, dropped, lang);
        }

        if desktop {
            self.picture_ui(ui, lang, &snapshot);

            if !self.hotkeys {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(tr(lang, Key::SessionHotkeysOff))
                        .size(11.0)
                        .color(MUTED),
                );
            }
        } else {
            egui::ScrollArea::vertical()
                .id_salt("session-tools")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    self.tools.ui(ui, &self.client, lang);
                });
        }

        ui.ctx().request_repaint_after(Duration::from_millis(16));
        back
    }

    /// Prompts, the update overlay and the reconnect loop.
    ///
    /// The controller never asks twice for the same device and version in one
    /// run, never offers a downgrade, and the host re-announces its version on
    /// every reconnect, so success is simply "the new version answered".
    fn update_ui(&mut self, ctx: &egui::Context, snapshot: &Snapshot, lang: Lang) {
        let now = std::time::Instant::now();
        if let Some(run) = self.update_run.as_mut() {
            if run.error.is_none() {
                if let Some(error) = snapshot.update_error.as_ref() {
                    run.error = Some(error.clone());
                }
            }
        }

        if self.update_run.is_some() {
            let mut done = false;
            let mut reconnect = false;
            {
                let run = self.update_run.as_mut().unwrap();
                let same = |a: &str, b: &str| {
                    planetdesk_core::version::compare(a.trim(), b.trim())
                        == Some(std::cmp::Ordering::Equal)
                };
                if run.plan.is_local() {
                    // The installer is starting: let it replace this process.
                    if snapshot.updating {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    } else if run.error.is_none() && run.started.elapsed() > updater::TIMEOUT {
                        run.error = Some(tr(lang, Key::UpdateTimeout).to_string());
                    }
                } else if snapshot.connected && same(&snapshot.host_version, &run.plan.version) {
                    done = true;
                } else if run.error.is_none() {
                    if run.started.elapsed() > updater::TIMEOUT {
                        run.error = Some(tr(lang, Key::UpdateTimeout).to_string());
                    } else if run.sent.load(std::sync::atomic::Ordering::SeqCst)
                        // Queued is not delivered: the upload drains on this
                        // session, so only reconnect once the host has dropped it.
                        && !snapshot.connected
                        && run
                        .last_attempt
                        .is_none_or(|t| t.elapsed() >= updater::RETRY)
                    {
                        run.last_attempt = Some(now);
                        reconnect = true;
                    }
                }
            }
            if done {
                let version = self
                    .update_run
                    .as_ref()
                    .map(|run| run.plan.version.clone())
                    .unwrap_or_default();
                updater::clear_resume();
                self.updated_toast = Some((now, version));
                self.update_run = None;
            } else if reconnect {
                self.reconnect();
            }
        }

        // Ask at most once per device and version, and never while a session
        // is still coming up or already updating.
        if self.update_run.is_none()
            && self.update_prompt.is_none()
            && snapshot.connected
            && !snapshot.updating
        {
            if let Some(plan) = updater::plan(
                &snapshot.host_version,
                snapshot.can_self_update,
                snapshot.update_offer.as_ref(),
            ) {
                if !updater::is_declined(&self.name, &plan) {
                    self.update_prompt = Some(plan);
                }
            }
        }

        self.update_prompt_ui(ctx, lang);
        self.update_overlay_ui(ctx, lang);
        self.update_toast_ui(ctx, lang);
        self.control_ui(ctx, snapshot, lang);
    }

    /// View-only badge and request button, the controller's handover prompt,
    /// and the last control result message. Draws over every tab.
    fn control_ui(&mut self, ctx: &egui::Context, snapshot: &Snapshot, lang: Lang) {
        if snapshot.view_only && !snapshot.handed_over {
            let top = if self.fullscreen { 56.0 } else { 52.0 };
            let mut request = false;
            egui::Area::new(egui::Id::new("pd-view-only"))
                .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-12.0, top))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(egui::Color32::from_black_alpha(225))
                        .corner_radius(10.0)
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(tr(lang, Key::ViewOnly))
                                        .size(13.0)
                                        .strong()
                                        .color(GOLD),
                                );
                                if snapshot.control_pending {
                                    ui.label(
                                        RichText::new(tr(lang, Key::ControlRequested))
                                            .size(12.0)
                                            .color(MUTED),
                                    );
                                } else if ui
                                    .button(tr(lang, Key::RequestControl))
                                    .clicked()
                                {
                                    request = true;
                                }
                            });
                        });
                });
            if request {
                self.client.request_control();
            }
        }

        if snapshot.control_request_id > 0 {
            let name = snapshot.control_request.trim();
            let text = if name.is_empty() {
                tr(lang, Key::ControlRequestAnonymous).to_string()
            } else {
                fill(tr(lang, Key::ControlRequestWants), name)
            };
            let mut answer: Option<bool> = None;
            egui::Modal::new(egui::Id::new("pd-control-request")).show(ctx, |ui| {
                ui.set_max_width(380.0);
                ui.label(
                    RichText::new(text)
                        .size(16.0)
                        .strong()
                        .color(TEXT),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(tr(lang, Key::Decline)).clicked() {
                        answer = Some(false);
                    }
                    if ui.button(tr(lang, Key::Accept)).clicked() {
                        answer = Some(true);
                    }
                });
            });
            if let Some(accept) = answer {
                self.client
                    .respond_control(snapshot.control_request_id, accept);
            }
        }

        if !snapshot.control_message.is_empty() {
            let mut dismiss = false;
            egui::Area::new(egui::Id::new("pd-control-message"))
                .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 56.0))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(egui::Color32::from_black_alpha(225))
                        .corner_radius(8.0)
                        .inner_margin(egui::Margin::symmetric(14, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&snapshot.control_message)
                                        .size(13.0)
                                        .color(TEXT),
                                );
                                if ui.small_button(tr(lang, Key::Close)).clicked() {
                                    dismiss = true;
                                }
                            });
                        });
                });
            if dismiss {
                self.client.clear_control_message();
            }
        }
    }

    fn update_prompt_ui(&mut self, ctx: &egui::Context, lang: Lang) {
        let Some(plan) = self.update_prompt.clone() else {
            return;
        };
        let local = plan.is_local();
        let title = if local {
            Key::UpdateLocalTitle
        } else {
            Key::UpdateRemoteTitle
        };
        let body = if local {
            Key::UpdateLocalBody
        } else {
            Key::UpdateRemoteBody
        };
        let mut choice: Option<bool> = None;
        egui::Modal::new(egui::Id::new("pd-update-prompt")).show(ctx, |ui| {
            ui.set_max_width(430.0);
            ui.label(
                RichText::new(tr(lang, title))
                    .size(17.0)
                    .strong()
                    .color(TEXT),
            );
            ui.add_space(6.0);
            ui.label(RichText::new(fill(tr(lang, body), &plan.version)).color(TEXT));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.button(tr(lang, Key::UpdateNow)).clicked() {
                    choice = Some(true);
                }
                if ui.button(tr(lang, Key::UpdateLater)).clicked() {
                    choice = Some(false);
                }
            });
        });
        match choice {
            Some(true) => self.begin_update(plan),
            Some(false) => {
                updater::decline(&self.name, &plan);
                self.update_prompt = None;
            }
            None => {}
        }
    }

    fn begin_update(&mut self, plan: updater::Plan) {
        // A retry must not read the previous attempt's error back as its own.
        if let Ok(mut shared) = self.client.shared().lock() {
            shared.update_error = None;
        }
        let control = self.client.control();
        let name = self.name.clone();
        let address = self.address.clone();
        let sent = updater::start(plan.clone(), control, name, address);
        self.update_run = Some(UpdateRun {
            sent,
            plan,
            started: std::time::Instant::now(),
            last_attempt: None,
            error: None,
        });
        self.update_prompt = None;
    }

    /// Reopens the session with the same credentials after the host restarts.
    fn reconnect(&mut self) {
        planetdesk_client::set_auth_token(self.auth_token.as_deref().unwrap_or(""));
        let own = std::env::var("COMPUTERNAME").unwrap_or_default();
        planetdesk_client::set_client_name(&own);
        planetdesk_client::set_local_cursor(true);
        self.client = Client::start_with_remote(self.address.clone(), self.remote.clone());
    }

    fn update_overlay_ui(&mut self, ctx: &egui::Context, lang: Lang) {
        let Some(run) = self.update_run.as_ref() else {
            return;
        };
        let text = if run.plan.is_local() {
            fill(tr(lang, Key::UpdatingLocal), &run.plan.version)
        } else {
            fill(tr(lang, Key::UpdatingRemote), &run.plan.version)
        };
        let error = run.error.clone();
        let plan = run.plan.clone();
        let mut retry = false;
        let mut cancel = false;
        egui::Area::new(egui::Id::new("pd-update-overlay"))
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(egui::Color32::from_black_alpha(225))
                    .corner_radius(12.0)
                    .inner_margin(egui::Margin::symmetric(22, 18))
                    .show(ui, |ui| {
                        ui.set_max_width(430.0);
                        ui.horizontal(|ui| {
                            if error.is_none() {
                                ui.spinner();
                            }
                            ui.label(RichText::new(&text).size(15.0).color(TEXT));
                        });
                        if let Some(reason) = error.as_ref() {
                            ui.add_space(8.0);
                            ui.label(RichText::new(reason).size(13.0).color(RED));
                            ui.add_space(10.0);
                            ui.horizontal(|ui| {
                                if ui.button(tr(lang, Key::UpdateRetry)).clicked() {
                                    retry = true;
                                }
                                if ui.button(tr(lang, Key::Cancel)).clicked() {
                                    cancel = true;
                                }
                            });
                        }
                    });
            });
        if retry {
            if plan.is_local() {
                // Start the download and install again from the top.
                self.begin_update(plan);
            } else {
                let sent = self
                    .update_run
                    .as_ref()
                    .is_some_and(|run| run.sent.load(std::sync::atomic::Ordering::SeqCst));
                if sent {
                    // The host already has the installer: just wait for it again.
                    if let Some(run) = self.update_run.as_mut() {
                        run.error = None;
                        run.started = std::time::Instant::now();
                        run.last_attempt = None;
                    }
                    self.reconnect();
                } else {
                    // The upload itself failed: send it again on this session.
                    self.begin_update(plan);
                }
            }
        } else if cancel {
            updater::decline(&self.name, &plan);
            if plan.is_local() {
                self.update_run = None;
            } else {
                self.update_run = None;
                updater::clear_resume();
            }
        }
        ctx.request_repaint();
    }

    fn update_toast_ui(&mut self, ctx: &egui::Context, lang: Lang) {
        const SHOW: f32 = 5.0;
        let Some((since, version)) = self.updated_toast.as_ref() else {
            return;
        };
        if since.elapsed().as_secs_f32() > SHOW {
            self.updated_toast = None;
            return;
        }
        let text = fill(tr(lang, Key::UpdatedTo), version);
        egui::Area::new(egui::Id::new("pd-updated-toast"))
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 56.0))
            .interactable(false)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(egui::Color32::from_black_alpha(210))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::symmetric(14, 8))
                    .show(ui, |ui| {
                        ui.label(RichText::new(text).size(14.0).color(TEXT));
                    });
            });
        ctx.request_repaint();
    }

    fn snapshot(&mut self) -> Snapshot {
        let shared_handle = self.client.shared();
        let mut shared = shared_handle.lock().unwrap();
        Snapshot {
            connected: shared.connected,
            replaced: shared.replaced,
            updating: shared.updating,
            view_only: shared.view_only,
            handed_over: shared.handed_over,
            control_pending: shared.control_pending,
            control_request_id: shared.control_request_id,
            control_request: shared.control_request.clone(),
            control_message: shared.control_message.clone(),
            host_version: shared.host_version.clone(),
            can_self_update: shared.can_self_update,
            update_offer: shared.update_offer.clone(),
            update_error: shared.update_error.clone(),
            error: shared.error.clone(),
            frames: shared.stats.frames,
            fps: shared.stats.fps,
            rtt_ms: shared.stats.rtt_ms(),
            width: shared.stats.width,
            height: shared.stats.height,
            frame: shared.frame.take(),
        }
    }

    fn status(&self, ui: &mut egui::Ui, lang: Lang, snapshot: &Snapshot) {
        let (text, color) = if self.update_run.is_some() || snapshot.updating {
            (tr(lang, Key::Updating).to_string(), MUTED)
        } else if self.shutdown {
            (tr(lang, Key::SessionEnded).to_string(), MUTED)
        } else if snapshot.replaced {
            (tr(lang, Key::SessionTaken).to_string(), MUTED)
        } else if snapshot.error.is_some() {
            (tr(lang, Key::SessionError).to_string(), RED)
        } else if !snapshot.connected {
            (fill(tr(lang, Key::SessionConnecting), &self.name), MUTED)
        } else if snapshot.frames == 0 {
            (tr(lang, Key::SessionWaiting).to_string(), MUTED)
        } else {
            let fps = format!("{:.0}", snapshot.fps);
            let rtt = format!("{:.0}", snapshot.rtt_ms);
            (
                fill(&fill(tr(lang, Key::SessionQuality), &fps), &rtt),
                MUTED,
            )
        };
        ui.label(RichText::new(text).size(12.0).color(color));
    }

    fn picture_ui(&mut self, ui: &mut egui::Ui, lang: Lang, snapshot: &Snapshot) {
        self.tip_toast(ui, lang);
        let video = if self.picture.x > 0.0 && self.picture.y > 0.0 {
            self.picture
        } else if snapshot.width > 0 && snapshot.height > 0 {
            Vec2::new(snapshot.width as f32, snapshot.height as f32)
        } else {
            Vec2::new(16.0, 9.0)
        };

        let mut available = ui.available_size();
        // Leave room for the hotkeys warning when it shows.
        if !self.fullscreen && !self.hotkeys {
            available.y = (available.y - 24.0).max(64.0);
        }
        let (area, response) = ui.allocate_exact_size(available, Sense::click_and_drag());
        let _response = response.on_hover_cursor(CursorIcon::Default);
        ui.painter().rect_filled(area, 0.0, Color32::BLACK);

        let picture = input::fit(area, video);
        if let Some(frame) = &snapshot.frame {
            self.picture = Vec2::new(frame.width as f32, frame.height as f32);
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [frame.width as usize, frame.height as usize],
                &frame.rgba,
            );
            let size = [frame.width as usize, frame.height as usize];
            if self.texture_size == size {
                if let Some(texture) = &mut self.texture {
                    texture.set(image, TextureOptions::LINEAR);
                }
            } else {
                self.texture_size = size;
                self.texture = Some(ui.ctx().load_texture(
                    "session-frame",
                    image,
                    TextureOptions::LINEAR,
                ));
            }
        }

        if let Some(texture) = &self.texture {
            ui.painter().image(
                texture.id(),
                picture,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }

        if snapshot.replaced {
            self.overlay(
                ui,
                picture,
                lang,
                Some((Key::SessionTaken, tr(lang, Key::SessionTakenBody))),
            );
        } else if let Some(error) = &snapshot.error {
            self.overlay(ui, picture, lang, Some((Key::SessionError, error)));
        } else if self.texture.is_none() {
            self.overlay(ui, picture, lang, None);
        }

        if snapshot.connected {
            if self.game {
                self.handle_game_pointer(ui);
            } else {
                self.handle_pointer(ui, picture);
            }
        }
    }

    /// Small toast for the first seconds of full screen or game mode.
    fn tip_toast(&mut self, ui: &mut egui::Ui, lang: Lang) {
        const SHOW: f32 = 3.0;
        const FADE: f32 = 0.6;
        let Some((since, key)) = self.tip else { return };
        let age = since.elapsed().as_secs_f32();
        if age > SHOW + FADE {
            self.tip = None;
            return;
        }
        let alpha = if age < SHOW {
            1.0
        } else {
            1.0 - (age - SHOW) / FADE
        };
        let ctx = ui.ctx().clone();
        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("pd-fullscreen-tip"))
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 56.0))
            .interactable(false)
            .order(egui::Order::Foreground)
            .show(&ctx, |ui| {
                ui.set_max_width(screen.width() * 0.8);
                egui::Frame::new()
                    .fill(egui::Color32::from_black_alpha((200.0 * alpha) as u8))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::symmetric(14, 8))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(tr(lang, key))
                                .size(14.0)
                                .color(egui::Color32::from_white_alpha((255.0 * alpha) as u8)),
                        );
                    });
            });
        ctx.request_repaint();
    }

    /// A thin strip at the top edge of the screen: hovering it reveals the
    /// way out of full screen.
    fn exit_fullscreen_strip(&mut self, ui: &mut egui::Ui, lang: Lang) {
        let screen = ui.ctx().screen_rect();
        let near_top = ui
            .input(|i| i.pointer.latest_pos())
            .is_some_and(|p| p.y < screen.top() + 48.0);
        if !near_top {
            return;
        }
        let ctx = ui.ctx().clone();
        egui::Area::new(egui::Id::new("pd-fullscreen-bar"))
            .fixed_pos(Pos2::new(screen.center().x - 90.0, screen.top() + 6.0))
            .show(&ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .button(format!("✕ {}", tr(lang, Key::SessionFullscreen)))
                            .clicked()
                        {
                            self.set_fullscreen(&ctx, false);
                        }
                        if ui
                            .button("🎮")
                            .on_hover_text(tr(lang, Key::SessionGameMode))
                            .clicked()
                        {
                            self.set_game(&ctx, true);
                        }
                    });
                });
            });
    }

    /// Game mode input: raw mouse deltas plus buttons and wheel.
    fn handle_game_pointer(&mut self, ui: &mut egui::Ui) {
        let (dx, dy, primary, secondary, middle, wheel) = ui.input(|i| {
            let (mut dx, mut dy) = (0.0f32, 0.0f32);
            for event in &i.events {
                if let egui::Event::MouseMoved(delta) = event {
                    dx += delta.x;
                    dy += delta.y;
                }
            }
            (
                dx,
                dy,
                i.pointer.button_down(egui::PointerButton::Primary),
                i.pointer.button_down(egui::PointerButton::Secondary),
                i.pointer.button_down(egui::PointerButton::Middle),
                i.raw_scroll_delta.y,
            )
        });
        let buttons = input::button_mask(primary, secondary, middle);
        let (dx, dy) = (dx.round() as i32, dy.round() as i32);
        if dx != 0 || dy != 0 || buttons != self.last_buttons {
            self.client.pointer_relative(dx, dy, buttons);
            self.last_buttons = buttons;
        }
        let step = input::wheel(wheel);
        if step != 0 {
            self.client.scroll(0, step);
        }
    }

    fn overlay(&self, ui: &mut egui::Ui, picture: Rect, lang: Lang, error: Option<(Key, &str)>) {
        if picture.width() < 120.0 || picture.height() < 80.0 {
            return;
        }
        let inner = picture.shrink2(Vec2::new(24.0, 24.0));
        ui.scope_builder(UiBuilder::new().max_rect(inner), |ui| {
            ui.with_layout(Layout::top_down(Align::Center), |ui| {
                ui.add_space((inner.height() * 0.5 - 40.0).max(0.0));
                if let Some((title, error)) = error {
                    ui.label(RichText::new(tr(lang, title)).size(14.0).strong().color(
                        if title == Key::SessionTaken {
                            TEXT
                        } else {
                            RED
                        },
                    ));
                    ui.add_space(4.0);
                    ui.add(egui::Label::new(RichText::new(error).size(12.0).color(TEXT)).wrap());
                } else {
                    ui.add(egui::Spinner::new());
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(tr(lang, Key::SessionWaiting))
                            .size(13.0)
                            .color(MUTED),
                    );
                }
            });
        });
    }

    fn handle_pointer(&mut self, ui: &mut egui::Ui, picture: Rect) {
        let (primary, secondary, middle) = ui.input(|i| {
            (
                i.pointer.button_down(egui::PointerButton::Primary),
                i.pointer.button_down(egui::PointerButton::Secondary),
                i.pointer.button_down(egui::PointerButton::Middle),
            )
        });
        let buttons = input::button_mask(primary, secondary, middle);
        let Some(pos) = ui.input(|i| i.pointer.latest_pos()) else {
            return;
        };
        let hovered = picture.contains(pos);

        if hovered {
            let dy = ui.input(|i| i.raw_scroll_delta.y);
            let step = input::wheel(dy);
            if step != 0 {
                self.client.scroll(0, step);
            }
        }

        if self.last_buttons != 0 && buttons == 0 {
            let (x, y) = self
                .last_pointer
                .map(|(x, y, _)| (x, y))
                .unwrap_or((0.5, 0.5));
            self.client.pointer(x, y, 0);
            self.last_pointer = Some((x, y, 0));
            self.last_buttons = 0;
            return;
        }

        if !hovered && self.last_buttons == 0 {
            return;
        }
        let Some((x, y)) = input::normalize(pos, picture) else {
            return;
        };
        if self.last_pointer == Some((x, y, buttons)) {
            return;
        }
        self.client.pointer(x, y, buttons);
        self.last_pointer = Some((x, y, buttons));
        self.last_buttons = buttons;
    }

    fn sync_modifiers(&mut self, ui: &mut egui::Ui) {
        let states = ui.input(|i| input::modifier_states(i.modifiers));
        for (index, (scancode, down)) in states.into_iter().enumerate() {
            if self.modifiers[index] != down {
                self.modifiers[index] = down;
                self.client.key(scancode, down);
            }
        }
    }

    fn handle_events(&mut self, ui: &mut egui::Ui) {
        let events = ui.input(|i| i.events.clone());
        for event in events {
            let egui::Event::Key {
                key,
                physical_key,
                pressed,
                repeat,
                ..
            } = event
            else {
                continue;
            };
            let Some(scancode) = input::scancode(physical_key.unwrap_or(key)) else {
                continue;
            };
            if repeat {
                // The host repeats held keys itself; a fresh down keeps parity.
                self.client.key(scancode, true);
            } else {
                self.send_key(scancode, pressed);
            }
        }
    }

    fn poll_hotkeys(&mut self, forward: bool) {
        if !self.hotkeys {
            return;
        }
        for (scancode, down) in hotkeys::poll() {
            if forward {
                self.send_key(scancode, down);
            }
        }
    }

    /// Sends a key transition only when it changes the held state.
    fn send_key(&mut self, scancode: u32, down: bool) {
        if down {
            if self.keys_down.insert(scancode) {
                self.client.key(scancode, true);
            }
        } else if self.keys_down.remove(&scancode) {
            self.client.key(scancode, false);
        }
    }

    fn release_all(&mut self) {
        for scancode in std::mem::take(&mut self.keys_down) {
            self.client.key(scancode, false);
        }
        for (index, (scancode, _)) in input::modifier_states(Default::default())
            .into_iter()
            .enumerate()
        {
            if self.modifiers[index] {
                self.modifiers[index] = false;
                self.client.key(scancode, false);
            }
        }
        if self.last_buttons != 0 && self.game {
            self.client.pointer_relative(0, 0, 0);
            self.last_buttons = 0;
        }
        if self.last_buttons != 0 {
            let (x, y) = self
                .last_pointer
                .map(|(x, y, _)| (x, y))
                .unwrap_or((0.5, 0.5));
            self.client.pointer(x, y, 0);
            self.last_pointer = Some((x, y, 0));
            self.last_buttons = 0;
        }
    }

    fn shutdown(&mut self) {
        if self.shutdown {
            return;
        }
        self.release_all();
        hotkeys::stop();
        self.hotkeys = false;
        self.shutdown = true;
    }
}

impl Drop for SessionView {
    fn drop(&mut self) {
        self.shutdown();
    }
}
