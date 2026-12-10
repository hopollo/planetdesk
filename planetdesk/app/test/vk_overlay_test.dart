import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/features/virtual_keys/vk_overlay.dart';
import 'package:planetdesk/features/virtual_keys/vk_plan.dart';

void main() {
  const wasd = VkKey(
    type: VkType.swipeHold,
    label: 'W+A+S+D',
    displayName: 'wasd',
    relX: 20,
    relY: 70,
    radius: 70,
  );

  test('swipe-hold maps each direction to its key', () {
    expect(swipeHoldLabels(wasd, const Offset(0, -60)), ['W']);
    expect(swipeHoldLabels(wasd, const Offset(-60, 0)), ['A']);
    expect(swipeHoldLabels(wasd, const Offset(0, 60)), ['S']);
    expect(swipeHoldLabels(wasd, const Offset(60, 0)), ['D']);
  });

  test('a tiny move keeps the pad neutral', () {
    expect(swipeHoldLabels(wasd, Offset.zero), isEmpty);
    expect(swipeHoldLabels(wasd, const Offset(3, 3)), isEmpty);
  });

  test('empty label lists produce no keys', () {
    const empty = VkKey(
      type: VkType.swipeHold,
      label: '',
      displayName: 'none',
      relX: 0,
      relY: 0,
    );
    expect(swipeHoldLabels(empty, const Offset(0, -50)), isEmpty);
  });
}
