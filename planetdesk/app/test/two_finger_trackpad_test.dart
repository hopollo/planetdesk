import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/features/session/two_finger_trackpad.dart';

void main() {
  late DateTime now;
  TwoFingerTrackpad pad() => TwoFingerTrackpad(clock: () => now);

  setUp(() => now = DateTime(2026, 1, 1, 12));

  test('one finger never starts the gesture', () {
    final trackpad = pad();
    expect(trackpad.add(1, const Offset(100, 100)), isFalse);
    expect(trackpad.active, isFalse);
    expect(trackpad.move(1, const Offset(100, 140)), isNull);
    expect(trackpad.remove(1), isFalse);
  });

  test('second finger starts the gesture and centroid scrolls', () {
    final trackpad = pad();
    trackpad.add(1, const Offset(100, 100));
    expect(trackpad.add(2, const Offset(200, 100)), isTrue);
    expect(trackpad.active, isTrue);

    // Both fingers move down 30 px: the centroid moves 30 px.
    expect(
      trackpad.move(1, const Offset(100, 130)),
      isA<TrackpadUpdate>().having((u) => u.isEmpty, 'isEmpty', true),
    );
    final update = trackpad.move(2, const Offset(200, 130));
    expect(update!.vertical, 1);
    expect(update.horizontal, 0);
    expect(trackpad.isTap, isFalse);
  });

  test('a two-finger drag produces horizontal notches without pinching', () {
    final trackpad = pad();
    trackpad.add(1, const Offset(100, 100));
    trackpad.add(2, const Offset(200, 100));
    // The first finger leads, so the span is briefly off. That must not be
    // mistaken for a pinch, and its travel is held until the second finger
    // catches up.
    final first = trackpad.move(1, const Offset(160, 100));
    expect(first!.pinching, isFalse);
    expect(first.isEmpty, isTrue);
    final update = trackpad.move(2, const Offset(260, 100));
    expect(update!.pinching, isFalse);
    expect(update.horizontal, 2);
    expect(update.vertical, 0);
  });

  test('spreading two fingers reports pinch instead of scroll', () {
    final trackpad = pad();
    trackpad.add(1, const Offset(400, 300));
    trackpad.add(2, const Offset(600, 300));

    // First move is ambiguous: hold it, do not scroll yet.
    final pending = trackpad.move(1, const Offset(380, 300));
    expect(pending!.pinching, isFalse);
    expect(pending.isEmpty, isTrue);

    // The span keeps growing, so this is a pinch.
    final latch = trackpad.move(1, const Offset(360, 300));
    expect(latch!.pinching, isTrue);
    expect(latch.scale, closeTo(1.2, 0.0001));
    expect(latch.focal.dx, closeTo(480, 0.0001));

    final next = trackpad.move(1, const Offset(320, 300));
    expect(next!.pinching, isTrue);
    expect(next.scale, closeTo(280 / 240, 0.0001));
    expect(trackpad.isTap, isFalse);
  });

  test('still two-finger tap is a right click candidate', () {
    final trackpad = pad();
    trackpad.add(1, const Offset(100, 100));
    trackpad.add(2, const Offset(200, 120));
    now = now.add(const Duration(milliseconds: 120));
    expect(trackpad.isTap, isTrue);
    expect(trackpad.remove(1), isFalse);
    expect(trackpad.remove(2), isTrue);
    expect(trackpad.isTap, isTrue);
  });

  test('a slow or travelling gesture is not a tap', () {
    final trackpad = pad();
    trackpad.add(1, const Offset(100, 100));
    trackpad.add(2, const Offset(200, 100));
    trackpad.move(1, const Offset(100, 130));
    trackpad.move(2, const Offset(200, 130));

    now = now.add(const Duration(seconds: 1));
    expect(trackpad.isTap, isFalse);

    trackpad.reset();
    expect(trackpad.active, isFalse);

    // Fast, but with enough travel to be a scroll.
    trackpad.add(1, const Offset(100, 100));
    trackpad.add(2, const Offset(200, 100));
    trackpad.move(1, const Offset(100, 160));
    trackpad.move(2, const Offset(200, 160));
    expect(trackpad.isTap, isFalse);
  });

  test('lifting one finger stops scrolling until the gesture ends', () {
    final trackpad = pad();
    trackpad.add(1, const Offset(100, 100));
    trackpad.add(2, const Offset(200, 100));
    expect(trackpad.remove(1), isFalse);
    expect(trackpad.active, isTrue);
    expect(trackpad.move(2, const Offset(200, 140)), isNull);
    expect(trackpad.remove(2), isTrue);
  });
}
