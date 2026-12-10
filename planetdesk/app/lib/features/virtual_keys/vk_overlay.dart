import 'dart:math' as math;

import 'package:flutter/material.dart';

import '../../core/theme.dart';
import 'vk_plan.dart';

/// Transparent overlay drawing a plan's keys on top of the remote surface.
///
/// Callbacks carry the pointer position inside the key so directional keys
/// ("W+A+S+D") can map the touch angle to a combination of physical keys.
class VkOverlay extends StatelessWidget {
  const VkOverlay({
    super.key,
    required this.plan,
    this.onKeyDown,
    this.onKeyMove,
    this.onKeyUp,
  });

  final VkPlan plan;
  final void Function(VkKey key, Offset local)? onKeyDown;
  final void Function(VkKey key, Offset local)? onKeyMove;
  final void Function(VkKey key, Offset local)? onKeyUp;

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, constraints) {
        return Stack(
          children: [
            for (final key in plan.keys)
              Positioned(
                left: constraints.maxWidth * key.relX / 100 - key.radius,
                top: constraints.maxHeight * key.relY / 100 - key.radius,
                child: _VkButton(
                  keyData: key,
                  onDown: onKeyDown,
                  onMove: onKeyMove,
                  onUp: onKeyUp,
                ),
              ),
          ],
        );
      },
    );
  }
}

class _VkButton extends StatefulWidget {
  const _VkButton({required this.keyData, this.onDown, this.onMove, this.onUp});

  final VkKey keyData;
  final void Function(VkKey key, Offset local)? onDown;
  final void Function(VkKey key, Offset local)? onMove;
  final void Function(VkKey key, Offset local)? onUp;

  @override
  State<_VkButton> createState() => _VkButtonState();
}

class _VkButtonState extends State<_VkButton> {
  bool _pressed = false;
  Offset _knob = Offset.zero;

  double get _diameter => widget.keyData.radius * 2;

  /// Offset from the key centre, clamped to the circle.
  Offset _centered(Offset local) {
    final r = _diameter / 2;
    var v = local - Offset(r, r);
    final len = v.distance;
    if (len > r) v = v * (r / len);
    return v;
  }

  @override
  Widget build(BuildContext context) {
    final d = _diameter;
    final icon = switch (widget.keyData.type) {
      VkType.swipeHold => Icons.gamepad,
      VkType.mouse => Icons.ads_click,
      VkType.wheel => Icons.swap_vert,
      VkType.macro => Icons.bolt,
      VkType.singleKey => null,
    };
    return Listener(
      onPointerDown: (event) {
        setState(() {
          _pressed = true;
          _knob = _centered(event.localPosition);
        });
        widget.onDown?.call(widget.keyData, _knob);
      },
      onPointerMove: (event) {
        if (!_pressed) return;
        final knob = _centered(event.localPosition);
        if ((knob - _knob).distance < 2) return;
        setState(() => _knob = knob);
        widget.onMove?.call(widget.keyData, knob);
      },
      onPointerUp: (event) {
        final knob = _centered(event.localPosition);
        if (!widget.keyData.pressAndLock) {
          setState(() {
            _pressed = false;
            _knob = Offset.zero;
          });
        }
        widget.onUp?.call(widget.keyData, knob);
      },
      onPointerCancel: (_) {
        setState(() {
          _pressed = false;
          _knob = Offset.zero;
        });
        widget.onUp?.call(widget.keyData, _knob);
      },
      child: AnimatedContainer(
        duration: const Duration(milliseconds: 90),
        width: d,
        height: d,
        decoration: BoxDecoration(
          shape: BoxShape.circle,
          color: _pressed
              ? PlanetTheme.accent.withValues(alpha: 0.85)
              : Colors.black.withValues(alpha: 0.45),
          border: Border.all(
            color: Colors.white.withValues(alpha: 0.35),
            width: 1.5,
          ),
          boxShadow: _pressed
              ? [
                  BoxShadow(
                    color: PlanetTheme.accent.withValues(alpha: 0.6),
                    blurRadius: 18,
                  ),
                ]
              : null,
        ),
        alignment: Alignment.center,
        child: Stack(
          alignment: Alignment.center,
          children: [
            if (widget.keyData.type == VkType.swipeHold && _pressed)
              Transform.translate(
                offset: _knob,
                child: Container(
                  width: d * 0.34,
                  height: d * 0.34,
                  decoration: BoxDecoration(
                    shape: BoxShape.circle,
                    color: Colors.white.withValues(alpha: 0.75),
                  ),
                ),
              )
            else
              Column(
                mainAxisAlignment: MainAxisAlignment.center,
                children: [
                  if (icon != null)
                    Icon(icon, size: d * 0.36, color: Colors.white),
                  Text(
                    widget.keyData.displayName,
                    style: TextStyle(
                      color: Colors.white,
                      fontSize: d * 0.2,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ],
              ),
          ],
        ),
      ),
    );
  }
}

/// Maps a swipe offset to the keys of a `direction_swipehold` key.
///
/// Labels are `+`-joined and ordered up, left, down, right (W+A+S+D), which is
/// the usual plan layout.
List<String> swipeHoldLabels(VkKey key, Offset offset) {
  final parts = key.label
      .split('+')
      .map((s) => s.trim())
      .where((s) => s.isNotEmpty)
      .toList();
  if (parts.isEmpty) return const [];
  final len = offset.distance;
  if (len < key.radius * 0.28) return const [];
  final angle = math.atan2(offset.dy, offset.dx); // 0 = right, +y = down
  const step = math.pi / 4;
  // Normalise to [0, 2pi) then take the sector whose centre is closest.
  final normalised = angle < 0 ? angle + 2 * math.pi : angle;
  final sector = ((normalised + step / 2) / step).floor() % 8;
  bool up = sector == 6 || sector == 7 || sector == 5;
  bool down = sector == 2 || sector == 1 || sector == 3;
  bool left = sector == 4 || sector == 3 || sector == 5;
  bool right = sector == 0 || sector == 1 || sector == 7;
  final out = <String>[];
  if (up) out.add(parts[0]);
  if (left && parts.length > 1) out.add(parts[1]);
  if (down && parts.length > 2) out.add(parts[2]);
  if (right && parts.length > 3) out.add(parts[3]);
  return out;
}
