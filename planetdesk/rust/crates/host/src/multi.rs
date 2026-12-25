//! Multi-viewer session hub.
//!
//! One connection owns input and capture (the controller). Additional
//! authenticated connections join as view-only viewers and receive the same
//! encoded audio/video fan-out. A viewer can ask the controller for control;
//! when the controller accepts, the host closes the viewer link with
//! "control granted" and promotes that viewer's stable session id when it
//! reconnects.

use bytes::BytesMut;
use planetdesk_protocol::{v1, Envelope};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::{broadcast, mpsc, Notify};

const MEDIA_BACKLOG: usize = 32;

/// Messages sent to a viewer connection's writer.
#[derive(Debug)]
pub enum ViewerEvent {
    Frame(BytesMut),
    Close { code: u32, reason: String },
}

/// What the host decided for an authenticated connection.
pub enum Admission {
    Controller {
        token: u64,
        reattached: bool,
    },
    Viewer {
        id: u64,
        capture_state: Option<BytesMut>,
        media: broadcast::Receiver<BytesMut>,
    },
}

pub enum RequestOutcome {
    Sent { request_id: u64 },
    AlreadyPending,
    NoController,
}

struct ControllerSlot {
    token: u64,
    name: String,
    session_id: String,
    tx: mpsc::UnboundedSender<BytesMut>,
    kick: Arc<Notify>,
}

struct ViewerSlot {
    name: String,
    session_id: String,
    tx: mpsc::UnboundedSender<ViewerEvent>,
    pending_request: Option<u64>,
}

struct PendingRequest {
    request_id: u64,
    viewer_id: u64,
}

struct PendingHandover {
    session_id: String,
}

struct Inner {
    controller: Option<ControllerSlot>,
    viewers: HashMap<u64, ViewerSlot>,
    pending_handover: Option<PendingHandover>,
    pending_request: Option<PendingRequest>,
    media: broadcast::Sender<BytesMut>,
    capture_state: Option<BytesMut>,
    refresh: Option<Arc<AtomicBool>>,
    next_id: u64,
    next_request: u64,
}

pub struct Hub {
    inner: Mutex<Inner>,
}

impl Hub {
    fn new() -> Self {
        let (media, _) = broadcast::channel(MEDIA_BACKLOG);
        Self {
            inner: Mutex::new(Inner {
                controller: None,
                viewers: HashMap::new(),
                pending_handover: None,
                pending_request: None,
                media,
                capture_state: None,
                refresh: None,
                next_id: 1,
                next_request: 1,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| {
            tracing::warn!("multi-viewer hub mutex poisoned; recovering");
            e.into_inner()
        })
    }

    /// Decides whether an authenticated connection becomes the controller or
    /// joins as a viewer. With multi-viewer off, any new connection replaces
    /// the current controller exactly like before.
    #[allow(clippy::too_many_arguments)]
    pub fn admit(
        &self,
        name: &str,
        session_id: &str,
        multi_viewer: bool,
        controller_tx: mpsc::UnboundedSender<BytesMut>,
        controller_kick: Arc<Notify>,
        viewer_tx: mpsc::UnboundedSender<ViewerEvent>,
    ) -> Admission {
        let mut g = self.lock();
        let pending_matches = !session_id.is_empty()
            && g
                .pending_handover
                .as_ref()
                .is_some_and(|p| p.session_id == session_id);
        if pending_matches {
            let pending = g.pending_handover.take().expect("checked above");
            let old = g.controller.take();
            let token = g.next_id;
            g.next_id += 1;
            g.controller = Some(ControllerSlot {
                token,
                name: planetdesk_core::relay::clean_device_name(name),
                session_id: session_id.to_string(),
                tx: controller_tx,
                kick: controller_kick,
            });
            if let Some(old) = old {
                old.kick.notify_one();
            }
            return Admission::Controller {
                token,
                reattached: true,
            };
        }

        // The controller coming back after a network change: its old link can
        // look alive here for many seconds, and must not demote it to viewer.
        let controller_active = g.controller.as_ref().is_some_and(|c| {
            !c.tx.is_closed() && (session_id.is_empty() || c.session_id != session_id)
        });
        if multi_viewer && controller_active {
            let id = g.next_id;
            g.next_id += 1;
            let capture_state = g.capture_state.clone();
            let media = g.media.subscribe();
            g.viewers.insert(
                id,
                ViewerSlot {
                    name: name.to_string(),
                    session_id: session_id.to_string(),
                    tx: viewer_tx,
                    pending_request: None,
                },
            );
            if let Some(refresh) = g.refresh.as_ref() {
                refresh.store(true, Ordering::Relaxed);
            }
            return Admission::Viewer {
                id,
                capture_state,
                media,
            };
        }

        // New controller (or the old takeover path when multi-viewer is off).
        let old = g.controller.take();
        let token = g.next_id;
        g.next_id += 1;
        g.controller = Some(ControllerSlot {
            token,
            name: planetdesk_core::relay::clean_device_name(name),
            session_id: session_id.to_string(),
            tx: controller_tx,
            kick: controller_kick,
        });
        g.pending_handover = None;
        if let Some(old) = old {
            old.kick.notify_one();
        }
        // A pending viewer request belonged to the old controller and can no
        // longer be answered.
        if let Some(req) = g.pending_request.take() {
            if let Some(viewer) = g.viewers.get_mut(&req.viewer_id) {
                viewer.pending_request = None;
                send_result(viewer, false, "Controller changed");
            }
        }
        Admission::Controller {
            token,
            reattached: false,
        }
    }

    /// Name and token of the device in control, for the tray message.
    pub fn controller(&self) -> Option<(String, u64)> {
        self.lock()
            .controller
            .as_ref()
            .filter(|c| !c.tx.is_closed())
            .map(|c| (c.name.clone(), c.token))
    }

    pub fn leave_controller(&self, token: u64) -> bool {
        let mut g = self.lock();
        if g.controller.as_ref().map(|c| c.token) != Some(token) {
            return false;
        }
        g.controller = None;
        g.capture_state = None;
        g.refresh = None;
        if let Some(req) = g.pending_request.take() {
            if let Some(viewer) = g.viewers.get_mut(&req.viewer_id) {
                viewer.pending_request = None;
                send_result(viewer, false, "Controller disconnected");
            }
        }
        true
    }

    pub fn remove_viewer(&self, id: u64) {
        let mut g = self.lock();
        g.viewers.remove(&id);
        if g.pending_request
            .as_ref()
            .is_some_and(|req| req.viewer_id == id)
        {
            g.pending_request = None;
        }
    }

    pub fn broadcast_media(&self, frame: BytesMut) {
        let _ = self.lock().media.send(frame);
    }

    pub fn set_capture_state(&self, state: BytesMut) {
        self.lock().capture_state = Some(state);
    }

    pub fn set_refresh(&self, refresh: Arc<AtomicBool>) {
        self.lock().refresh = Some(refresh);
    }

    pub fn request_keyframe(&self) {
        if let Some(refresh) = self.lock().refresh.as_ref() {
            refresh.store(true, Ordering::Relaxed);
        }
    }

    pub fn request_control(&self, viewer_id: u64) -> RequestOutcome {
        let mut g = self.lock();
        let Some(controller_tx) = g
            .controller
            .as_ref()
            .filter(|c| !c.tx.is_closed())
            .map(|c| c.tx.clone())
        else {
            return RequestOutcome::NoController;
        };
        let request_id = g.next_request;
        g.next_request += 1;
        let Some(viewer) = g.viewers.get_mut(&viewer_id) else {
            return RequestOutcome::NoController;
        };
        if viewer.pending_request.is_some() {
            return RequestOutcome::AlreadyPending;
        }
        viewer.pending_request = Some(request_id);
        let viewer_name = viewer.name.clone();
        g.pending_request = Some(PendingRequest {
            request_id,
            viewer_id,
        });
        let notice = encode_body(v1::envelope::Body::ControlRequestNotice(
            v1::ControlRequestNotice {
                request_id,
                viewer_name,
            },
        ));
        match notice {
            Some(bytes) => {
                if controller_tx.send(bytes).is_ok() {
                    RequestOutcome::Sent { request_id }
                } else {
                    g.pending_request = None;
                    if let Some(viewer) = g.viewers.get_mut(&viewer_id) {
                        viewer.pending_request = None;
                    }
                    RequestOutcome::NoController
                }
            }
            None => RequestOutcome::NoController,
        }
    }

    pub fn respond_control(
        &self,
        controller_token: u64,
        request_id: u64,
        accepted: bool,
    ) -> bool {
        let mut g = self.lock();
        if g.controller.as_ref().map(|c| c.token) != Some(controller_token) {
            return false;
        }
        let Some(pending) = g.pending_request.as_ref() else {
            return false;
        };
        if pending.request_id != request_id {
            return false;
        }
        let pending = g.pending_request.take().expect("checked above");
        let Some(viewer) = g.viewers.get_mut(&pending.viewer_id) else {
            return false;
        };
        viewer.pending_request = None;
        if accepted {
            let Some(viewer) = g.viewers.remove(&pending.viewer_id) else {
                return false;
            };
            let session_id = viewer.session_id;
            if let Some(bytes) = encode_body(v1::envelope::Body::ControlResult(v1::ControlResult {
                accepted: true,
                message: "Control granted".into(),
            })) {
                let _ = viewer.tx.send(ViewerEvent::Frame(bytes));
            }
            let _ = viewer.tx.send(ViewerEvent::Close {
                code: 426,
                reason: "control granted".into(),
            });
            g.pending_handover = Some(PendingHandover { session_id });
            if let Some(old) = g.controller.as_ref() {
                old.kick.notify_one();
            }
        } else {
            send_result(viewer, false, "Control request declined");
        }
        true
    }

    #[cfg(test)]
    fn controller_exists(&self) -> bool {
        self.lock().controller.is_some()
    }
}

fn send_result(viewer: &mut ViewerSlot, accepted: bool, message: &str) {
    if let Some(bytes) = encode_body(v1::envelope::Body::ControlResult(v1::ControlResult {
        accepted,
        message: message.to_string(),
    })) {
        let _ = viewer.tx.send(ViewerEvent::Frame(bytes));
    }
}

fn encode_body(body: v1::envelope::Body) -> Option<BytesMut> {
    planetdesk_core::encode_envelope(&Envelope {
        seq: 0,
        body: Some(body),
    })
    .ok()
}

static HUB: OnceLock<Hub> = OnceLock::new();

pub fn hub() -> &'static Hub {
    HUB.get_or_init(Hub::new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;
    use std::time::Duration;

    fn channels() -> (
        mpsc::UnboundedSender<BytesMut>,
        mpsc::UnboundedReceiver<BytesMut>,
        mpsc::UnboundedSender<ViewerEvent>,
        mpsc::UnboundedReceiver<ViewerEvent>,
        Arc<Notify>,
    ) {
        let (ctx, crx) = mpsc::unbounded_channel();
        let (vtx, vrx) = mpsc::unbounded_channel();
        (ctx, crx, vtx, vrx, Arc::new(Notify::new()))
    }

    fn decode(bytes: &[u8]) -> Envelope {
        let mut buf = BytesMut::from(bytes);
        let (kind, body) = planetdesk_core::decode_frame(&mut buf)
            .expect("frame")
            .expect("complete frame");
        assert_eq!(kind, planetdesk_core::frame::KIND_CONTROL);
        Envelope::decode(body).expect("envelope")
    }

    #[tokio::test]
    async fn multi_viewer_fans_media_and_requests_keyframe() {
        let hub = Hub::new();
        let (ctx, _crx, vtx, _vrx, kick) = channels();
        let first = hub.admit("PC", "controller-1", true, ctx, kick, vtx);
        assert!(matches!(
            first,
            Admission::Controller {
                reattached: false,
                ..
            }
        ));

        let refresh = Arc::new(AtomicBool::new(false));
        hub.set_refresh(refresh.clone());
        hub.set_capture_state(BytesMut::from(&b"state"[..]));

        let (ctx2, _crx2, vtx2, _vrx2, kick2) = channels();
        let second = hub.admit("Phone", "viewer-1", true, ctx2, kick2, vtx2);
        let Admission::Viewer {
            mut media,
            capture_state,
            ..
        } = second
        else {
            panic!("second connection must be a viewer");
        };
        assert!(refresh.load(Ordering::Relaxed));
        assert_eq!(capture_state.as_deref(), Some(&b"state"[..]));

        let frame = BytesMut::from(&b"video"[..]);
        hub.broadcast_media(frame.clone());
        let got = tokio::time::timeout(Duration::from_millis(100), media.recv())
            .await
            .expect("frame arrives")
            .expect("broadcast open");
        assert_eq!(got, frame);
    }

    #[tokio::test]
    async fn control_request_is_relayed_and_can_be_declined() {
        let hub = Hub::new();
        let (ctx, mut crx, vtx, _vrx, kick) = channels();
        let Admission::Controller { token, .. } =
            hub.admit("PC", "controller-1", true, ctx, kick, vtx)
        else {
            panic!("controller expected");
        };
        let (vctx, _vcrx, vtx2, mut vrx2, vkick2) = channels();
        let Admission::Viewer { id, .. } =
            hub.admit("Phone", "viewer-1", true, vctx, vkick2, vtx2)
        else {
            panic!("viewer expected");
        };

        let RequestOutcome::Sent { request_id } = hub.request_control(id) else {
            panic!("request should be relayed");
        };
        let notice = decode(&crx.recv().await.expect("notice"));
        let Some(v1::envelope::Body::ControlRequestNotice(n)) = notice.body else {
            panic!("expected control request notice");
        };
        assert_eq!(n.request_id, request_id);
        assert_eq!(n.viewer_name, "Phone");

        assert!(hub.respond_control(token, request_id, false));
        let ViewerEvent::Frame(bytes) = vrx2.recv().await.expect("result") else {
            panic!("control result frame expected");
        };
        let result = decode(&bytes);
        let Some(v1::envelope::Body::ControlResult(r)) = result.body else {
            panic!("expected control result");
        };
        assert!(!r.accepted);
        assert!(r.message.contains("declined"));
        assert!(matches!(
            hub.request_control(id),
            RequestOutcome::Sent { .. }
        ));
    }

    #[tokio::test]
    async fn accepted_handover_promotes_reconnecting_viewer_without_disturbing_viewers() {
        let hub = Hub::new();
        let (ctx, _crx, vtx, _vrx, old_kick) = channels();
        let Admission::Controller { token: old_token, .. } =
            hub.admit("PC", "controller-1", true, ctx, old_kick.clone(), vtx)
        else {
            panic!("controller expected");
        };
        let (vctx, _vcrx, vtx2, mut vrx2, vkick2) = channels();
        let Admission::Viewer { id, .. } =
            hub.admit("Laptop", "viewer-session", true, vctx, vkick2, vtx2)
        else {
            panic!("viewer expected");
        };

        let RequestOutcome::Sent { request_id } = hub.request_control(id) else {
            panic!("request should be relayed");
        };
        assert!(hub.respond_control(old_token, request_id, true));
        assert!(tokio::time::timeout(Duration::from_millis(100), old_kick.notified())
            .await
            .is_ok());
        let ViewerEvent::Frame(bytes) = vrx2.recv().await.expect("result") else {
            panic!("result frame expected");
        };
        let Some(v1::envelope::Body::ControlResult(r)) = decode(&bytes).body else {
            panic!("control result expected");
        };
        assert!(r.accepted);
        assert!(matches!(
            vrx2.recv().await,
            Some(ViewerEvent::Close { code: 426, .. })
        ));

        // The kicked controller's cleanup must not clear the promoted role.
        assert!(hub.leave_controller(old_token));
        let (nctx, _ncrx, nvtx, _nvrx, nkick) = channels();
        let promoted = hub.admit("Laptop", "viewer-session", true, nctx, nkick, nvtx);
        let Admission::Controller { token: new_token, reattached } = promoted else {
            panic!("reconnecting viewer must become controller");
        };
        assert!(reattached);
        assert_eq!(hub.controller(), Some(("Laptop".to_string(), new_token)));
        assert_ne!(new_token, old_token);
        assert!(hub.controller_exists());
    }

    #[tokio::test]
    async fn a_controller_reconnecting_over_its_dead_link_keeps_control() {
        let hub = Hub::new();
        let (ctx, _crx, vtx, _vrx, old_kick) = channels();
        let Admission::Controller { token: old_token, .. } =
            hub.admit("Phone", "phone-session", true, ctx, old_kick.clone(), vtx)
        else {
            panic!("controller expected");
        };
        let (ctx2, _crx2, vtx2, _vrx2, kick2) = channels();
        let Admission::Controller { token, .. } =
            hub.admit("Phone", "phone-session", true, ctx2, kick2, vtx2)
        else {
            panic!("the same session must stay in control");
        };
        assert!(tokio::time::timeout(Duration::from_millis(100), old_kick.notified())
            .await
            .is_ok());
        assert!(!hub.leave_controller(old_token));
        assert_eq!(hub.controller(), Some(("Phone".to_string(), token)));
    }

    #[tokio::test]
    async fn multi_viewer_off_keeps_single_controller_takeover() {
        let hub = Hub::new();
        let (ctx, _crx, vtx, _vrx, old_kick) = channels();
        let Admission::Controller { token: old_token, .. } =
            hub.admit("Old", "old-session", false, ctx, old_kick.clone(), vtx)
        else {
            panic!("controller expected");
        };
        let (ctx2, _crx2, vtx2, _vrx2, kick2) = channels();
        let next = hub.admit("New", "new-session", false, ctx2, kick2, vtx2);
        let Admission::Controller {
            token: new_token, ..
        } = next
        else {
            panic!("takeover must stay the default");
        };
        assert!(tokio::time::timeout(Duration::from_millis(100), old_kick.notified())
            .await
            .is_ok());
        assert!(!hub.leave_controller(old_token));
        assert!(hub.controller_exists());
        assert!(hub.leave_controller(new_token));
        assert!(!hub.controller_exists());
    }
}
