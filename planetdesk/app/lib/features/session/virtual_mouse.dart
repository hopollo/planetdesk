import 'dart:async';

import 'package:flutter/gestures.dart' show kTouchSlop;
import 'package:flutter/material.dart';

/// On-screen mouse, laid out like StarDesk's pointer mode.
///
/// Collapsed it is a small glass bubble docked at the edge of the picture.
/// Expanded it is a round drag pad carrying an arrow cursor just outside its
/// top-left: the arrow tip is the host pointer, so dragging the pad drives the
/// remote mouse. The buttons live apart, in [VirtualMouseButtons].
class VirtualMouse extends StatefulWidget {
  /// Size of the expanded drag pad (without the cursor / close overhang).
  static const Size expandedSize = Size(_Pad.size, _Pad.size);

  /// Size of the collapsed bubble.
  static const Size puckSize = Size(32, 32);

  /// Cursor tip relative to the expanded pad's top-left corner.
  static const Offset cursorOffset = Offset(-22, -6);

  /// Padding around the pad that holds the painted cursor and close button.
  static const Offset bodyOffset = Offset(_Pad.padLeft, _Pad.padTop);

  const VirtualMouse({
    super.key,
    required this.expanded,
    required this.onExpand,
    required this.onCollapse,
    required this.onDrag,
    required this.onDragStart,
    required this.onDragEnd,
  });

  final bool expanded;
  final VoidCallback onExpand;
  final VoidCallback onCollapse;

  /// Finger travel in logical pixels since the last event.
  final ValueChanged<Offset> onDrag;

  /// The pad is being held: it owns the pointer until it lifts.
  final VoidCallback onDragStart;
  final VoidCallback onDragEnd;

  /// Full size of the expanded widget, including cursor and close overhang.
  static const Size layoutSize = Size(
    _Pad.size + _Pad.padLeft + _Pad.padRight,
    _Pad.size + _Pad.padTop + _Pad.padBottom,
  );

  @override
  State<VirtualMouse> createState() => _VirtualMouseState();
}

class _VirtualMouseState extends State<VirtualMouse> {
  /// Last finger position while dragging, in global pixels.
  Offset? _dragFrom;

  /// Bubble drag bookkeeping: a tap expands, travel repositions.
  Offset? _bubbleDown;
  bool _bubbleMoved = false;

  bool _held = false;

  void _bubbleStart(PointerDownEvent event) {
    _bubbleDown = event.position;
    _dragFrom = event.position;
    _bubbleMoved = false;
  }

  void _bubbleMove(PointerMoveEvent event) {
    final down = _bubbleDown;
    final last = _dragFrom;
    if (down == null || last == null) return;
    if (!_bubbleMoved) {
      if ((event.position - down).distance < kTouchSlop) return;
      _bubbleMoved = true;
      widget.onDragStart();
    }
    _dragFrom = event.position;
    final delta = event.position - last;
    if (delta != Offset.zero) widget.onDrag(delta);
  }

  void _bubbleEnd({required bool cancelled}) {
    if (_bubbleMoved) {
      widget.onDragEnd();
    } else if (!cancelled && _bubbleDown != null) {
      widget.onExpand();
    }
    _bubbleDown = null;
    _dragFrom = null;
    _bubbleMoved = false;
  }

  void _padEnd() {
    _dragFrom = null;
    setState(() => _held = false);
    widget.onDragEnd();
  }

  @override
  Widget build(BuildContext context) {
    if (!widget.expanded) {
      return Listener(
        behavior: HitTestBehavior.opaque,
        onPointerDown: _bubbleStart,
        onPointerMove: _bubbleMove,
        onPointerUp: (_) => _bubbleEnd(cancelled: false),
        onPointerCancel: (_) => _bubbleEnd(cancelled: true),
        child: Container(
          width: VirtualMouse.puckSize.width,
          height: VirtualMouse.puckSize.height,
          decoration: BoxDecoration(
            color: MousePalette.glass,
            shape: BoxShape.circle,
            border: Border.all(color: MousePalette.rim),
          ),
          child: const Icon(
            Icons.mouse_outlined,
            size: 18,
            color: Colors.white,
          ),
        ),
      );
    }

    // The whole footprint absorbs touches, including the padding that only
    // carries the painted cursor, so nothing reaches the video underneath.
    return Listener(
      behavior: HitTestBehavior.opaque,
      child: SizedBox(
        width: VirtualMouse.layoutSize.width,
        height: VirtualMouse.layoutSize.height,
        child: Stack(
          clipBehavior: Clip.none,
          children: [
            Positioned.fill(
              child: IgnorePointer(
                child: CustomPaint(painter: _PadPainter(held: _held)),
              ),
            ),
            Positioned(
              left: _Pad.padLeft,
              top: _Pad.padTop,
              width: _Pad.size,
              height: _Pad.size,
              child: Listener(
                key: const Key('vm-pad'),
                behavior: HitTestBehavior.opaque,
                onPointerDown: (event) {
                  _dragFrom = event.position;
                  setState(() => _held = true);
                  widget.onDragStart();
                },
                onPointerMove: (event) {
                  final from = _dragFrom;
                  if (from == null) return;
                  _dragFrom = event.position;
                  final delta = event.position - from;
                  if (delta != Offset.zero) widget.onDrag(delta);
                },
                onPointerUp: (_) => _padEnd(),
                onPointerCancel: (_) => _padEnd(),
                child: const SizedBox.expand(),
              ),
            ),
            // Fold it back into the bubble.
            Positioned(
              left: _Pad.padLeft + _Pad.size + 4,
              top: _Pad.padTop - 4,
              width: _Pad.closeSize,
              height: _Pad.closeSize,
              child: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onTap: widget.onCollapse,
                child: Container(
                  decoration: BoxDecoration(
                    color: MousePalette.glass,
                    shape: BoxShape.circle,
                    border: Border.all(color: MousePalette.rim),
                  ),
                  child: const Icon(Icons.close, size: 14, color: Colors.white),
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// Dark glass with a blue accent, after StarDesk's pointer-mode drawables
/// (#444444 at 40% bodies, #3A7BFC pressed state, white-on-dark strokes).
class MousePalette {
  static const glass = Color(0x8C2B2E33);
  static const glassPressed = Color(0xCC585858);
  static const rim = Color(0x40FFFFFF);
  static const accent = Color(0xFF3A7BFC);
  static const accentPressed = Color(0xFF275BD6);
  static const ink = Color(0xE6FFFFFF);
}

class _Pad {
  static const double size = 56;
  static const double padLeft = 28;
  static const double padTop = 12;
  static const double padRight = 30;
  static const double padBottom = 4;
  static const double closeSize = 24;
}

class _PadPainter extends CustomPainter {
  const _PadPainter({required this.held});

  final bool held;

  @override
  void paint(Canvas canvas, Size size) {
    canvas.save();
    canvas.translate(_Pad.padLeft, _Pad.padTop);
    const c = Offset(_Pad.size / 2, _Pad.size / 2);
    const r = _Pad.size / 2;

    canvas.drawCircle(
      c.translate(0, 1.5),
      r,
      Paint()
        ..color = Colors.black.withValues(alpha: 0.18)
        ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 4),
    );
    canvas.drawCircle(
      c,
      r,
      Paint()..color = held ? MousePalette.glassPressed : MousePalette.glass,
    );
    canvas.drawCircle(
      c,
      r - 0.5,
      Paint()
        ..color = MousePalette.rim
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1,
    );

    // Four-way move glyph: four small chevrons around a dot.
    final ink = Paint()
      ..color = held ? MousePalette.accent : MousePalette.ink
      ..style = PaintingStyle.stroke
      ..strokeWidth = 2
      ..strokeCap = StrokeCap.round
      ..strokeJoin = StrokeJoin.round;
    for (var i = 0; i < 4; i++) {
      canvas.save();
      canvas.translate(c.dx, c.dy);
      canvas.rotate(i * 1.5707963);
      canvas.drawPath(
        Path()
          ..moveTo(-4, -12)
          ..lineTo(0, -16)
          ..lineTo(4, -12),
        ink,
      );
      canvas.restore();
    }
    canvas.drawCircle(c, 3, Paint()..color = ink.color);

    canvas.translate(
      VirtualMouse.cursorOffset.dx,
      VirtualMouse.cursorOffset.dy,
    );
    paintMouseCursor(canvas);
    canvas.restore();
  }

  @override
  bool shouldRepaint(_PadPainter old) => old.held != held;
}

/// StarDesk's pointer outline (ic_mouse_pointer, 24-unit viewport), scaled up
/// a touch and anchored so the tip is the origin.
void paintMouseCursor(Canvas canvas) {
  const s = 1.35;
  final arrow = Path()
    ..moveTo(0, 0)
    ..lineTo(10.88 * s, 6.45 * s)
    ..lineTo(6.57 * s, 7.73 * s)
    ..lineTo(9.34 * s, 12.66 * s)
    ..quadraticBezierTo(9.55 * s, 13.2 * s, 9.15 * s, 13.41 * s)
    ..lineTo(6.7 * s, 14.86 * s)
    ..quadraticBezierTo(6.2 * s, 15.1 * s, 6.02 * s, 14.66 * s)
    ..lineTo(3.23 * s, 9.7 * s)
    ..lineTo(0, 12.89 * s)
    ..close();
  canvas.drawPath(
    arrow.shift(const Offset(0, 1)),
    Paint()
      ..color = Colors.black.withValues(alpha: 0.3)
      ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 1.5),
  );
  canvas.drawPath(arrow, Paint()..color = Colors.white);
  canvas.drawPath(
    arrow,
    Paint()
      ..color = const Color(0xFF040B18)
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1.2
      ..strokeJoin = StrokeJoin.round,
  );
}

/// StarDesk-style button cluster: round left and right mouse buttons side by
/// side, and a separate scroll roller (drag to scroll, tap the ends to roll
/// once or hold to keep rolling, tap the centre for a middle click).
class VirtualMouseButtons extends StatefulWidget {
  static const double buttonSize = 52;
  static const double gap = 20;
  static const Size rollerSize = Size(30, 110);

  /// Size of the left/right pair.
  static const Size pairSize = Size(buttonSize * 2 + gap, buttonSize);

  const VirtualMouseButtons({
    super.key,
    required this.onButton,
    required this.onScroll,
    required this.onDrag,
    this.roller = false,
  });

  /// A mouse button changed state: 1 left, 2 right, 4 middle.
  final void Function(int mask, bool down) onButton;

  /// One wheel notch, positive scrolls down.
  final ValueChanged<int> onScroll;

  /// Sliding a held button drags the cursor with the button down.
  final ValueChanged<Offset> onDrag;

  /// Build the scroll roller instead of the left/right pair.
  final bool roller;

  @override
  State<VirtualMouseButtons> createState() => _VirtualMouseButtonsState();
}

class _VirtualMouseButtonsState extends State<VirtualMouseButtons> {
  int _held = 0;
  final Map<int, Offset> _fingers = {};

  double _wheelRun = 0;
  double? _wheelFrom;
  Timer? _wheelRepeat;
  bool _wheelDragged = false;
  int _wheelZone = 0;

  @override
  void dispose() {
    _wheelRepeat?.cancel();
    // Closing the mouse mid-click must not leave a button stuck on the PC.
    for (final mask in const [1, 2, 4]) {
      if (_held & mask != 0) widget.onButton(mask, false);
    }
    super.dispose();
  }

  void _press(int mask) {
    setState(() => _held |= mask);
    widget.onButton(mask, true);
  }

  void _release(int mask) {
    if (_held & mask == 0) return;
    setState(() => _held &= ~mask);
    widget.onButton(mask, false);
  }

  Widget _button(int mask, String key) {
    return Listener(
      key: Key(key),
      behavior: HitTestBehavior.opaque,
      onPointerDown: (e) {
        _fingers[e.pointer] = e.position;
        _press(mask);
      },
      onPointerMove: (e) {
        final from = _fingers[e.pointer];
        if (from == null) return;
        _fingers[e.pointer] = e.position;
        final delta = e.position - from;
        if (delta != Offset.zero) widget.onDrag(delta);
      },
      onPointerUp: (e) {
        _fingers.remove(e.pointer);
        _release(mask);
      },
      onPointerCancel: (e) {
        _fingers.remove(e.pointer);
        _release(mask);
      },
      child: CustomPaint(
        size: const Size.square(VirtualMouseButtons.buttonSize),
        painter: _ButtonPainter(right: mask == 2, down: _held & mask != 0),
      ),
    );
  }

  void _wheelStop() {
    _wheelRepeat?.cancel();
    _wheelRepeat = null;
  }

  Widget _roller() {
    const size = VirtualMouseButtons.rollerSize;
    return Listener(
      key: const Key('vm-roller'),
      behavior: HitTestBehavior.opaque,
      onPointerDown: (e) {
        _wheelRun = 0;
        _wheelFrom = e.position.dy;
        _wheelDragged = false;
        final y = e.localPosition.dy;
        _wheelZone = y < size.height / 3
            ? -1
            : y > size.height * 2 / 3
            ? 1
            : 0;
        if (_wheelZone != 0) {
          final dir = _wheelZone;
          widget.onScroll(dir * 120);
          _wheelRepeat = Timer.periodic(
            const Duration(milliseconds: 110),
            (_) => widget.onScroll(dir * 120),
          );
        }
        setState(() {});
      },
      onPointerMove: (e) {
        final from = _wheelFrom;
        if (from == null) return;
        _wheelFrom = e.position.dy;
        _wheelRun += e.position.dy - from;
        if (_wheelRun.abs() >= 6) {
          _wheelDragged = true;
          _wheelStop();
        }
        while (_wheelRun.abs() >= 16) {
          final dir = _wheelRun.isNegative ? -1 : 1;
          _wheelRun -= dir * 16;
          widget.onScroll(dir * 120);
        }
      },
      onPointerUp: (_) {
        _wheelStop();
        if (_wheelZone == 0 && !_wheelDragged && _wheelFrom != null) {
          // Centre tap: a middle click.
          widget.onButton(4, true);
          widget.onButton(4, false);
        }
        _wheelFrom = null;
        setState(() => _wheelZone = 0);
      },
      onPointerCancel: (_) {
        _wheelStop();
        _wheelFrom = null;
        setState(() => _wheelZone = 0);
      },
      child: CustomPaint(
        size: size,
        painter: _RollerPainter(active: _wheelFrom != null, zone: _wheelZone),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    if (widget.roller) return _roller();
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        _button(1, 'vm-left'),
        const SizedBox(width: VirtualMouseButtons.gap),
        _button(2, 'vm-right'),
      ],
    );
  }
}

/// A round glass button holding a white mouse silhouette whose left or right
/// cap is blue: StarDesk's ic_pointer_left/right_mouse.
class _ButtonPainter extends CustomPainter {
  const _ButtonPainter({required this.right, required this.down});

  final bool right;
  final bool down;

  @override
  void paint(Canvas canvas, Size size) {
    final scale = size.width / 44;
    canvas.save();
    canvas.scale(scale);
    if (right) {
      canvas.translate(44, 0);
      canvas.scale(-1, 1);
    }
    canvas.drawCircle(
      const Offset(22, 22),
      22,
      Paint()..color = down ? MousePalette.glassPressed : MousePalette.glass,
    );
    canvas.drawCircle(
      const Offset(22, 22),
      21.5,
      Paint()
        ..color = MousePalette.rim
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1,
    );
    final body = RRect.fromRectAndCorners(
      const Rect.fromLTRB(13, 10.5, 31, 33.5),
      topLeft: const Radius.circular(9),
      topRight: const Radius.circular(9),
      bottomLeft: const Radius.circular(8),
      bottomRight: const Radius.circular(8),
    );
    canvas.drawRRect(
      body,
      Paint()..color = Colors.white.withValues(alpha: down ? 0.9 : 0.6),
    );
    canvas.drawRRect(
      body,
      Paint()
        ..color = const Color(0xFF040B18)
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1,
    );
    canvas.drawRRect(
      RRect.fromRectAndCorners(
        const Rect.fromLTRB(15, 12, 21.4, 18),
        topLeft: const Radius.circular(6),
        bottomLeft: const Radius.circular(1),
        bottomRight: const Radius.circular(1),
        topRight: const Radius.circular(1),
      ),
      Paint()..color = down ? MousePalette.accentPressed : MousePalette.accent,
    );
    canvas.restore();
  }

  @override
  bool shouldRepaint(_ButtonPainter old) =>
      old.down != down || old.right != right;
}

/// StarDesk's roller: a translucent pill with up/down chevrons and a dot.
class _RollerPainter extends CustomPainter {
  const _RollerPainter({required this.active, required this.zone});

  final bool active;
  final int zone;

  @override
  void paint(Canvas canvas, Size size) {
    final pill = RRect.fromRectAndRadius(
      Offset.zero & size,
      Radius.circular(size.width / 2),
    );
    canvas.drawRRect(
      pill,
      Paint()..color = active ? MousePalette.glassPressed : MousePalette.glass,
    );
    canvas.drawRRect(
      pill.deflate(0.5),
      Paint()
        ..color = MousePalette.rim
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1,
    );
    final cx = size.width / 2;
    Paint fill(int z) =>
        Paint()..color = zone == z ? MousePalette.accent : MousePalette.ink;
    canvas.drawPath(
      Path()
        ..moveTo(cx, 12)
        ..lineTo(cx - 6, 20)
        ..lineTo(cx + 6, 20)
        ..close(),
      fill(-1),
    );
    canvas.drawPath(
      Path()
        ..moveTo(cx, size.height - 12)
        ..lineTo(cx - 6, size.height - 20)
        ..lineTo(cx + 6, size.height - 20)
        ..close(),
      fill(1),
    );
    canvas.drawCircle(Offset(cx, size.height / 2), 4, fill(0));
  }

  @override
  bool shouldRepaint(_RollerPainter old) =>
      old.active != active || old.zone != zone;
}
