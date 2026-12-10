import 'dart:math' as math;
import 'dart:ui' show Offset, Rect, Size;

/// Zoom and pan applied to the streamed picture inside the video box.
///
/// The picture is always letterboxed with `BoxFit.contain`, then scaled about
/// the box centre and moved by [pan]. Keeping the geometry here means the
/// Flutter overlay, the native SurfaceView rect and pointer mapping all use the
/// same numbers, so a tap lands on the pixel the user sees.
class RemoteViewTransform {
  const RemoteViewTransform({
    this.scale = 1.0,
    this.pan = Offset.zero,
    this.nudge = Offset.zero,
  });

  /// Unclamped screen shift on top of zoom and pan. The on-screen mouse uses
  /// it to slide the picture away from an edge, leaving an empty margin so the
  /// mouse body stays on screen while its tip reaches the remote corner.
  final Offset nudge;

  RemoteViewTransform withNudge(Offset value) =>
      RemoteViewTransform(scale: scale, pan: pan, nudge: value);

  static const double minScale = 1.0;
  static const double maxScale = 4.0;

  /// 1.0 is fit-to-box; [pan] is ignored at that scale.
  final double scale;

  /// Screen-space offset in logical pixels, applied after scaling.
  final Offset pan;

  bool get isIdentity => scale <= minScale + 0.001;

  /// The letterboxed picture rect without zoom, in box coordinates.
  Rect baseRect(Size box, Size image) {
    if (box.isEmpty || image.width <= 0 || image.height <= 0) {
      return Rect.zero;
    }
    final fit = math.min(box.width / image.width, box.height / image.height);
    final width = image.width * fit;
    final height = image.height * fit;
    return Rect.fromLTWH(
      (box.width - width) / 2,
      (box.height - height) / 2,
      width,
      height,
    );
  }

  /// The visible picture rect after zoom and pan, in box coordinates.
  Rect viewRect(Size box, Size image) {
    final base = baseRect(box, image);
    if (base.isEmpty || isIdentity) return base.shift(nudge);
    final centre = Offset(box.width / 2, box.height / 2) + pan + nudge;
    return Rect.fromCenter(
      center: centre,
      width: base.width * scale,
      height: base.height * scale,
    );
  }

  /// Maps a real on-screen point to normalized picture coordinates.
  ///
  /// Returns null outside the picture, including the letterbox and any area the
  /// zoomed picture no longer covers.
  Offset? toNormalized(Offset local, Size box, Size image) {
    final base = baseRect(box, image);
    if (base.isEmpty) return null;
    final centre = Offset(box.width / 2, box.height / 2);
    final unwound = (local - nudge - centre - pan) / scale + centre;
    if (unwound.dx < base.left ||
        unwound.dy < base.top ||
        unwound.dx > base.right ||
        unwound.dy > base.bottom) {
      return null;
    }
    return Offset(
      (unwound.dx - base.left) / base.width,
      (unwound.dy - base.top) / base.height,
    );
  }

  /// Inverse of [toNormalized]: where a normalized picture point is drawn.
  Offset toLocal(Offset normalized, Size box, Size image) {
    final base = baseRect(box, image);
    if (base.isEmpty) return Offset.zero;
    final point = Offset(
      base.left + normalized.dx * base.width,
      base.top + normalized.dy * base.height,
    );
    if (isIdentity) return point + nudge;
    final centre = Offset(box.width / 2, box.height / 2);
    return centre + (point - centre) * scale + pan + nudge;
  }

  /// Zooms to [nextScale] while keeping [focal] (in box coordinates) fixed.
  RemoteViewTransform zoomed(
    double nextScale, {
    required Offset focal,
    required Size box,
    required Size image,
  }) {
    final target = nextScale.clamp(minScale, maxScale);
    if ((target - scale).abs() < 0.0001) return this;
    final centre = Offset(box.width / 2, box.height / 2);
    final ratio = target / scale;
    final nextPan = (focal - centre) * (1 - ratio) + pan * ratio;
    return RemoteViewTransform(
      scale: target,
      pan: nextPan,
      nudge: nudge,
    ).clamped(box, image);
  }

  /// Adds a screen-space delta, keeping the picture inside the box.
  RemoteViewTransform pannedBy(Offset delta, Size box, Size image) {
    if (isIdentity || delta == Offset.zero) return this;
    return RemoteViewTransform(
      scale: scale,
      pan: pan + delta,
      nudge: nudge,
    ).clamped(box, image);
  }

  /// Keeps the zoomed picture covering the box where it is larger, and centred
  /// where it is still smaller (for example a tall desktop on a wide screen).
  RemoteViewTransform clamped(Size box, Size image) {
    if (isIdentity) return RemoteViewTransform(nudge: nudge);
    final base = baseRect(box, image);
    if (base.isEmpty) return RemoteViewTransform(nudge: nudge);
    final maxX = math.max(0.0, (base.width * scale - box.width) / 2);
    final maxY = math.max(0.0, (base.height * scale - box.height) / 2);
    return RemoteViewTransform(
      scale: scale,
      pan: Offset(pan.dx.clamp(-maxX, maxX), pan.dy.clamp(-maxY, maxY)),
      nudge: nudge,
    );
  }

  /// Pulls the picture up until its bottom edge lies on the box's bottom edge.
  ///
  /// Used while the phone keyboard is open: the keyboard covers everything
  /// below the box, so the last row of the remote screen (the taskbar) would
  /// otherwise be drawn underneath it. The horizontal pan is kept.
  RemoteViewTransform bottomPinned(Size box, Size image) {
    if (isIdentity) return RemoteViewTransform(nudge: nudge);
    final base = baseRect(box, image);
    if (base.isEmpty) return RemoteViewTransform(nudge: nudge);
    final maxY = math.max(0.0, (base.height * scale - box.height) / 2);
    return RemoteViewTransform(
      scale: scale,
      pan: Offset(pan.dx, -maxY),
      nudge: nudge,
    );
  }
}
