import 'dart:ui' show Offset;

/// Notches produced by one trackpad move.
class TrackpadUpdate {
  const TrackpadUpdate({
    this.vertical = 0,
    this.horizontal = 0,
    this.scale = 1.0,
    this.pan = Offset.zero,
    this.focal = Offset.zero,
    this.pinching = false,
  });

  final int vertical;
  final int horizontal;

  /// Span ratio for this move. Only meaningful while [pinching] is true.
  final double scale;

  /// Centroid movement in screen pixels, used to pan a zoomed picture.
  final Offset pan;

  /// Current centroid, the focal point for pinch zoom.
  final Offset focal;

  /// True once the two fingers are clearly spreading or closing. From then on
  /// the gesture zooms instead of scrolling until both fingers lift.
  final bool pinching;

  bool get isEmpty => vertical == 0 && horizontal == 0;
}

/// Turns two pointers on the video surface into trackpad input.
///
/// One pointer is left to the normal mouse modes. As soon as a second pointer
/// lands, their centroid drives scrolling and a short, still two-finger tap is
/// reported as a right click. Keeping this outside `SessionPage` makes the
/// timing and threshold rules testable without a live session.
class TwoFingerTrackpad {
  TwoFingerTrackpad({
    DateTime Function()? clock,
    this.verticalNotch = 24,
    this.horizontalNotch = 30,
    this.tapSlop = 12,
    this.pinchSlop = 12,
    this.tapTimeout = const Duration(milliseconds: 450),
  }) : _clock = clock ?? DateTime.now;

  final DateTime Function() _clock;
  final double verticalNotch;
  final double horizontalNotch;
  final double tapSlop;
  final double pinchSlop;
  final Duration tapTimeout;

  final Map<int, Offset> _points = <int, Offset>{};
  Offset _lastCentroid = Offset.zero;
  double _startSpan = 0;
  double _lastSpan = 0;
  double _pinchSpan = 0;
  double _runY = 0;
  double _runX = 0;
  double _travel = 0;
  bool _active = false;
  bool _scrolled = false;
  bool _spanPending = false;
  bool _pinching = false;
  DateTime? _startedAt;

  bool get active => _active;
  bool get isTap {
    final started = _startedAt;
    if (!_active || _scrolled || started == null) return false;
    return _travel <= tapSlop && _clock().difference(started) <= tapTimeout;
  }

  Offset get centroid => _centroid;

  /// Distance between the first two fingers, or 0 when fewer than two.
  double get _span {
    if (_points.length < 2) return 0;
    final points = _points.values.take(2).toList(growable: false);
    return (points[0] - points[1]).distance;
  }

  Offset get _centroid {
    if (_points.isEmpty) return Offset.zero;
    var sum = Offset.zero;
    for (final point in _points.values) {
      sum += point;
    }
    return sum / _points.length.toDouble();
  }

  /// Adds a pointer. Returns true on the transition to a two-finger gesture,
  /// so the caller can cancel the single-finger click that was in progress.
  bool add(int pointer, Offset position) {
    _points[pointer] = position;
    if (_active || _points.length < 2) return false;
    _active = true;
    _lastCentroid = _centroid;
    _startSpan = _span;
    _lastSpan = _startSpan;
    _pinchSpan = _startSpan;
    _runY = 0;
    _runX = 0;
    _travel = 0;
    _scrolled = false;
    _spanPending = false;
    _pinching = false;
    _startedAt = _clock();
    return true;
  }

  /// Updates a pointer and returns wheel notches or a pinch update.
  TrackpadUpdate? move(int pointer, Offset position) {
    if (!_active || !_points.containsKey(pointer)) return null;
    _points[pointer] = position;
    if (_points.length < 2) return null;
    final next = _centroid;
    final delta = next - _lastCentroid;
    _lastCentroid = next;
    _travel += delta.distance;

    final span = _span;
    final spanChanged = (span - _lastSpan).abs();
    _lastSpan = span;
    // A two-finger scroll moves both fingers together, so the span stays
    // nearly constant. Sequential move events briefly stretch it while one
    // finger leads the other; only keep zooming when the span stays off the
    // starting distance for a second move. This avoids turning every scroll
    // into a zoom.
    if ((span - _startSpan).abs() > pinchSlop) {
      if (_spanPending && spanChanged > 0) {
        if (!_pinching) {
          _pinching = true;
          // Apply the span change accumulated while the gesture was ambiguous.
          _pinchSpan = _startSpan;
          // Notches counted while the gesture was ambiguous belong to a
          // scroll; a real pinch must not also wheel the host.
          _runY = 0;
          _runX = 0;
        }
      }
      _spanPending = true;
    } else {
      _spanPending = false;
    }

    if (_pinching) {
      _scrolled = true;
      final scale = _pinchSpan > 0 ? span / _pinchSpan : 1.0;
      _pinchSpan = span;
      return TrackpadUpdate(
        scale: scale,
        pan: delta,
        focal: next,
        pinching: true,
      );
    }

    _runY += delta.dy;
    _runX += delta.dx;

    if (_spanPending) {
      // Hold the notches until the gesture resolves: if the fingers settle
      // back to a scroll the accumulated travel is emitted next move, and if
      // they keep spreading it is discarded when pinch wins.
      return TrackpadUpdate(pan: delta, focal: next);
    }

    var vertical = 0;
    var horizontal = 0;
    while (_runY.abs() >= verticalNotch) {
      final direction = _runY.isNegative ? -1 : 1;
      _runY -= direction * verticalNotch;
      vertical += direction;
    }
    while (_runX.abs() >= horizontalNotch) {
      final direction = _runX.isNegative ? -1 : 1;
      _runX -= direction * horizontalNotch;
      horizontal += direction;
    }
    if (vertical != 0 || horizontal != 0) _scrolled = true;
    return TrackpadUpdate(vertical: vertical, horizontal: horizontal);
  }

  /// Removes a pointer. True when the gesture is over and [isTap] can be read.
  bool remove(int pointer) {
    _points.remove(pointer);
    return _active && _points.isEmpty;
  }

  void reset() {
    _points.clear();
    _active = false;
    _scrolled = false;
    _travel = 0;
    _runY = 0;
    _runX = 0;
    _spanPending = false;
    _pinching = false;
    _startSpan = 0;
    _lastSpan = 0;
    _pinchSpan = 0;
    _startedAt = null;
  }
}
