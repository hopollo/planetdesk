import 'dart:async';

import 'package:flutter/gestures.dart' show kTouchSlop;
import 'package:flutter/material.dart';

/// On-screen mouse.
///
/// Collapsed it is a small dark bubble docked at the edge of the picture.
/// Tapping the bubble unfolds a mouse-shaped puck: left and right buttons over
/// the front half, a wheel strip with up/down arrows, a middle button and a
/// palm rest you drag. An arrow cursor is painted just outside the puck's
/// top-left corner and the tip of that arrow is the host pointer, so dragging
/// the puck drives the remote mouse.
class VirtualMouse extends StatefulWidget {
  /// Size of the expanded mouse body (without the cursor / close overhang).
  static const Size expandedSize = Size(110, 121);

  /// Size of the collapsed bubble.
  static const Size puckSize = Size(32, 32);

  /// Cursor tip relative to the expanded body's top-left corner.
  static const Offset cursorOffset = Offset(-22, 2);

  /// Padding around the body that holds the painted cursor and close button.
  static const Offset bodyOffset = Offset(28, 8);

  const VirtualMouse({
    super.key,
    required this.expanded,
    required this.onExpand,
    required this.onCollapse,
    required this.onDrag,
    required this.onDragStart,
    required this.onDragEnd,
    required this.onButton,
    required this.onScroll,
  });

  final bool expanded;
  final VoidCallback onExpand;
  final VoidCallback onCollapse;

  /// Finger travel in logical pixels since the last event.
  final ValueChanged<Offset> onDrag;

  /// The palm rest is being held: the puck owns the pointer until it lifts.
  final VoidCallback onDragStart;
  final VoidCallback onDragEnd;

  /// A mouse button changed state: 1 left, 2 right, 4 middle.
  final void Function(int mask, bool down) onButton;

  /// One wheel notch, positive scrolls down.
  final ValueChanged<int> onScroll;

  /// Full size of the expanded widget, including cursor and close overhang.
  static const Size layoutSize = Size(
    _MouseShape.width + _MouseShape.padLeft + _MouseShape.padRight,
    _MouseShape.height + _MouseShape.padTop + _MouseShape.padBottom,
  );

  @override
  State<VirtualMouse> createState() => _VirtualMouseState();
}

class _VirtualMouseState extends State<VirtualMouse> {
  int _held = 0;

  /// Finger travel on the wheel that has not become a notch yet.
  double _wheelRun = 0;
  Timer? _wheelRepeat;
  int _wheelDirection = 0;

  /// Last finger position while dragging the puck, in global pixels.
  Offset? _dragFrom;

  /// Bubble drag bookkeeping: a tap expands, travel repositions.
  Offset? _bubbleDown;
  Offset? _bubbleLast;
  bool _bubbleMoved = false;

  /// Last finger position on the wheel.
  double? _wheelFrom;

  @override
  void dispose() {
    _wheelRepeat?.cancel();
    // Closing the mouse mid-click must not leave a button stuck down on the PC.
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

  /// Fingers holding a button, with their last position: sliding a held
  /// button drags the cursor with the button down (select, drag and drop).
  final Map<int, Offset> _buttonFingers = {};

  void _buttonDown(int mask, PointerDownEvent e) {
    _buttonFingers[e.pointer] = e.position;
    _press(mask);
  }

  void _buttonMove(PointerMoveEvent e) {
    final from = _buttonFingers[e.pointer];
    if (from == null) return;
    _buttonFingers[e.pointer] = e.position;
    final delta = e.position - from;
    if (delta != Offset.zero) widget.onDrag(delta);
  }

  void _buttonUp(int mask, int pointer) {
    _buttonFingers.remove(pointer);
    _release(mask);
  }

  void _wheelTick(int direction) {
    _wheelDirection = direction;
    widget.onScroll(direction * 120);
  }

  /// A tap rolls the wheel once; a hold keeps rolling, like a real wheel.
  void _wheelStart(int direction) {
    _wheelRepeat?.cancel();
    _wheelTick(direction);
    _wheelRepeat = Timer.periodic(const Duration(milliseconds: 110), (_) {
      if (_wheelDirection != 0) widget.onScroll(_wheelDirection * 120);
    });
  }

  void _wheelStop() {
    _wheelRepeat?.cancel();
    _wheelRepeat = null;
  }

  void _bubbleStart(PointerDownEvent event) {
    _bubbleDown = event.position;
    _bubbleLast = event.position;
    _bubbleMoved = false;
  }

  void _bubbleMove(PointerMoveEvent event) {
    final down = _bubbleDown;
    final last = _bubbleLast;
    if (down == null || last == null) return;
    if (!_bubbleMoved) {
      if ((event.position - down).distance < kTouchSlop) return;
      _bubbleMoved = true;
      widget.onDragStart();
    }
    final delta = event.position - last;
    _bubbleLast = event.position;
    if (delta != Offset.zero) widget.onDrag(delta);
  }

  void _bubbleEnd() {
    if (_bubbleMoved) {
      widget.onDragEnd();
    } else if (_bubbleDown != null) {
      widget.onExpand();
    }
    _bubbleDown = null;
    _bubbleLast = null;
    _bubbleMoved = false;
  }

  void _bubbleCancel() {
    if (_bubbleMoved) widget.onDragEnd();
    _bubbleDown = null;
    _bubbleLast = null;
    _bubbleMoved = false;
  }

  @override
  Widget build(BuildContext context) {
    if (!widget.expanded) {
      return Listener(
        behavior: HitTestBehavior.opaque,
        onPointerDown: _bubbleStart,
        onPointerMove: _bubbleMove,
        onPointerUp: (_) => _bubbleEnd(),
        onPointerCancel: (_) => _bubbleCancel(),
        child: Container(
          width: VirtualMouse.puckSize.width,
          height: VirtualMouse.puckSize.height,
          decoration: BoxDecoration(
            color: _Palette.glass,
            shape: BoxShape.circle,
            border: Border.all(color: _Palette.rim),
          ),
          child: const Icon(
            Icons.mouse_outlined,
            size: 18,
            color: Colors.white,
          ),
        ),
      );
    }

    const body = Rect.fromLTWH(
      _MouseShape.padLeft,
      _MouseShape.padTop,
      _MouseShape.width,
      _MouseShape.height,
    );
    const wheel = Rect.fromLTWH(
      _MouseShape.wheelLeft,
      _MouseShape.wheelTop,
      _MouseShape.wheelWidth,
      _MouseShape.wheelHeight,
    );
    const middle = Rect.fromLTWH(
      _MouseShape.middleLeft,
      _MouseShape.middleTop,
      _MouseShape.middleWidth,
      _MouseShape.middleHeight,
    );

    // The whole footprint absorbs touches, including the padding that only
    // carries the painted cursor, so nothing reaches the video pointer layer
    // underneath the widget.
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
                child: CustomPaint(
                  painter: _MousePainter(
                    leftDown: _held & 1 != 0,
                    rightDown: _held & 2 != 0,
                    middleDown: _held & 4 != 0,
                  ),
                ),
              ),
            ),
            // Palm rest and gaps: drag the puck and the cursor follows.
            Positioned.fromRect(
              rect: body,
              child: Listener(
                behavior: HitTestBehavior.opaque,
                onPointerDown: (event) {
                  _dragFrom = event.position;
                  widget.onDragStart();
                },
                onPointerMove: (event) {
                  final from = _dragFrom;
                  if (from == null) return;
                  _dragFrom = event.position;
                  final delta = event.position - from;
                  if (delta != Offset.zero) widget.onDrag(delta);
                },
                onPointerUp: (_) {
                  _dragFrom = null;
                  widget.onDragEnd();
                },
                onPointerCancel: (_) {
                  _dragFrom = null;
                  widget.onDragEnd();
                },
                child: const SizedBox.expand(),
              ),
            ),
            // Left and right halves over the front of the shell.
            Positioned(
              left: body.left,
              top: body.top,
              width: body.width / 2 - 1,
              height: _MouseShape.buttonsBottom,
              child: Listener(
                behavior: HitTestBehavior.opaque,
                onPointerDown: (e) => _buttonDown(1, e),
                onPointerMove: _buttonMove,
                onPointerUp: (e) => _buttonUp(1, e.pointer),
                onPointerCancel: (e) => _buttonUp(1, e.pointer),
                child: const SizedBox.expand(),
              ),
            ),
            Positioned(
              left: body.left + body.width / 2 + 1,
              top: body.top,
              width: body.width / 2 - 1,
              height: _MouseShape.buttonsBottom,
              child: Listener(
                behavior: HitTestBehavior.opaque,
                onPointerDown: (e) => _buttonDown(2, e),
                onPointerMove: _buttonMove,
                onPointerUp: (e) => _buttonUp(2, e.pointer),
                onPointerCancel: (e) => _buttonUp(2, e.pointer),
                child: const SizedBox.expand(),
              ),
            ),
            // Wheel: tap an arrow to roll once, drag or hold to keep rolling.
            Positioned.fromRect(
              rect: wheel,
              child: Listener(
                behavior: HitTestBehavior.opaque,
                onPointerDown: (event) {
                  _wheelRun = 0;
                  _wheelFrom = event.position.dy;
                  final up = event.localPosition.dx < wheel.width / 2;
                  _wheelStart(up ? -1 : 1);
                },
                onPointerMove: (event) {
                  final from = _wheelFrom;
                  if (from == null) return;
                  _wheelFrom = event.position.dy;
                  _wheelRun += event.position.dy - from;
                  if (_wheelRun.abs() >= 6) _wheelStop();
                  while (_wheelRun.abs() >= 16) {
                    final direction = _wheelRun.isNegative ? -1 : 1;
                    _wheelRun -= direction * 16;
                    _wheelTick(direction);
                  }
                },
                onPointerUp: (_) {
                  _wheelFrom = null;
                  _wheelStop();
                },
                onPointerCancel: (_) {
                  _wheelFrom = null;
                  _wheelStop();
                },
                child: const SizedBox.expand(),
              ),
            ),
            // Middle button below the wheel.
            Positioned.fromRect(
              rect: middle,
              child: Listener(
                behavior: HitTestBehavior.opaque,
                onPointerDown: (_) => _press(4),
                onPointerUp: (_) => _release(4),
                onPointerCancel: (_) => _release(4),
                child: const SizedBox.expand(),
              ),
            ),
            // Fold it back into the bubble.
            Positioned(
              left: body.right + 10,
              top: body.top + 4,
              width: _MouseShape.closeSize,
              height: _MouseShape.closeSize,
              child: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onTap: widget.onCollapse,
                child: Container(
                  decoration: BoxDecoration(
                    color: _Palette.glass,
                    shape: BoxShape.circle,
                    border: Border.all(color: _Palette.rim),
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
class _Palette {
  static const glass = Color(0x8C2B2E33);
  static const rim = Color(0x40FFFFFF);
  static const accent = Color(0xFF3A7BFC);
  static const seam = Color(0x33FFFFFF);
  static const ink = Color(0xE6FFFFFF);
}

/// Shared geometry so painting and touch targets cannot drift apart.
class _MouseShape {
  static const double width = 110;
  static const double height = 121;

  static const double padLeft = 28;
  static const double padTop = 8;
  static const double padRight = 36;
  static const double padBottom = 6;

  /// Where the buttons end and the palm rest starts.
  static const double buttonsBottom = height * 0.58;

  static const double wheelWidth = 26;
  static const double wheelHeight = 42;
  static const double wheelLeft = padLeft + width / 2 - wheelWidth / 2;
  static const double wheelTop = padTop + 15;

  static const double middleWidth = 20;
  static const double middleHeight = 22;
  static const double middleLeft = padLeft + width / 2 - middleWidth / 2;
  static const double middleTop = padTop + height * 0.78;

  static const double closeSize = 24;
}

class _MousePainter extends CustomPainter {
  const _MousePainter({
    required this.leftDown,
    required this.rightDown,
    required this.middleDown,
  });

  final bool leftDown;
  final bool rightDown;
  final bool middleDown;

  @override
  void paint(Canvas canvas, Size size) {
    const w = _MouseShape.width;
    const h = _MouseShape.height;
    const split = _MouseShape.buttonsBottom;

    canvas.save();
    canvas.translate(_MouseShape.padLeft, _MouseShape.padTop);

    final shell = RRect.fromRectAndCorners(
      const Rect.fromLTWH(0, 0, w, h),
      topLeft: Radius.circular(w * 0.44),
      topRight: Radius.circular(w * 0.44),
      bottomLeft: Radius.circular(w * 0.3),
      bottomRight: Radius.circular(w * 0.3),
    );

    // Faint shadow so the glass reads on light desktops too.
    canvas.drawRRect(
      shell.shift(const Offset(0, 1.5)),
      Paint()
        ..color = Colors.black.withValues(alpha: 0.18)
        ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 4),
    );

    // Dark translucent shell: the desktop stays visible through it.
    canvas.drawRRect(shell, Paint()..color = _Palette.glass);

    // Pressed buttons light up in the accent colour.
    final pressed = Paint()..color = _Palette.accent.withValues(alpha: 0.85);
    canvas.save();
    canvas.clipRRect(shell);
    if (leftDown) {
      canvas.drawRect(const Rect.fromLTWH(0, 0, w / 2 - 1, split), pressed);
    }
    if (rightDown) {
      canvas.drawRect(Rect.fromLTWH(w / 2 + 1, 0, w / 2 - 1, split), pressed);
    }
    canvas.restore();

    // Seams: the two buttons on top, the palm rest below.
    final seam = Paint()
      ..color = _Palette.seam
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1
      ..strokeCap = StrokeCap.round;
    canvas.drawLine(const Offset(w / 2, 1), const Offset(w / 2, split), seam);
    canvas.drawLine(const Offset(1, split), const Offset(w - 1, split), seam);

    // Wheel strip: a rounded outline with an up arrow on its left half and a
    // down arrow on its right half.
    final wheel = Rect.fromLTWH(
      _MouseShape.wheelLeft - _MouseShape.padLeft,
      _MouseShape.wheelTop - _MouseShape.padTop,
      _MouseShape.wheelWidth,
      _MouseShape.wheelHeight,
    );
    final wheelRRect = RRect.fromRectAndRadius(
      wheel,
      const Radius.circular(13),
    );
    canvas.drawRRect(
      wheelRRect,
      Paint()..color = Colors.white.withValues(alpha: 0.14),
    );
    canvas.drawRRect(
      wheelRRect,
      Paint()
        ..color = _Palette.rim
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1,
    );
    _drawTriangle(
      canvas,
      Offset(wheel.center.dx - 5, wheel.center.dy),
      4.5,
      up: true,
    );
    _drawTriangle(
      canvas,
      Offset(wheel.center.dx + 5, wheel.center.dy),
      4.5,
      up: false,
    );

    // Middle button, a small outlined pill below the wheel.
    final middle = Rect.fromLTWH(
      _MouseShape.middleLeft - _MouseShape.padLeft,
      _MouseShape.middleTop - _MouseShape.padTop,
      _MouseShape.middleWidth,
      _MouseShape.middleHeight,
    );
    final middleRRect = RRect.fromRectAndRadius(
      middle,
      const Radius.circular(9),
    );
    canvas.drawRRect(
      middleRRect,
      Paint()
        ..color = middleDown
            ? _Palette.accent
            : Colors.white.withValues(alpha: 0.14),
    );
    canvas.drawRRect(
      middleRRect,
      Paint()
        ..color = _Palette.rim
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1,
    );
    canvas.drawCircle(middle.center, 2.5, Paint()..color = _Palette.ink);

    // Outline last, so it sits on top of the fills.
    canvas.drawRRect(
      shell,
      Paint()
        ..color = _Palette.rim
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1,
    );

    // Host-style arrow cursor just outside the top-left corner. The arrow tip
    // is the pointer; the puck only carries it.
    canvas.translate(
      VirtualMouse.cursorOffset.dx,
      VirtualMouse.cursorOffset.dy,
    );
    _paintCursor(canvas);

    canvas.restore();
  }

  void _drawTriangle(
    Canvas canvas,
    Offset centre,
    double half, {
    required bool up,
  }) {
    final path = Path()
      ..moveTo(centre.dx, centre.dy + (up ? -half : half))
      ..lineTo(centre.dx - half, centre.dy + (up ? half : -half))
      ..lineTo(centre.dx + half, centre.dy + (up ? half : -half))
      ..close();
    canvas.drawPath(
      path,
      Paint()
        ..color = _Palette.ink
        ..style = PaintingStyle.fill,
    );
  }

  /// StarDesk's pointer outline (ic_mouse_pointer, 24-unit viewport, tip at
  /// 0.5,0.574), scaled up a touch and anchored so the tip is the origin.
  void _paintCursor(Canvas canvas) {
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

  @override
  bool shouldRepaint(_MousePainter old) =>
      old.leftDown != leftDown ||
      old.rightDown != rightDown ||
      old.middleDown != middleDown;
}
