import 'dart:ui' show Offset, Size;

import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/features/session/remote_view_transform.dart';

void main() {
  const box = Size(1000, 1000);

  test('contain fit letterboxes a wide picture', () {
    const transform = RemoteViewTransform();
    final rect = transform.baseRect(box, const Size(1920, 1080));
    expect(rect.width, 1000);
    expect(rect.height, closeTo(562.5, 0.001));
    expect(rect.top, closeTo(218.75, 0.001));
  });

  test('identity mapping reaches every corner', () {
    const transform = RemoteViewTransform();
    const image = Size(1000, 1000);
    expect(transform.toNormalized(Offset.zero, box, image), Offset.zero);
    expect(
      transform.toNormalized(const Offset(1000, 1000), box, image),
      const Offset(1, 1),
    );
    expect(
      transform.toNormalized(const Offset(500, 500), box, image),
      const Offset(0.5, 0.5),
    );
    expect(transform.toNormalized(const Offset(-1, 500), box, image), isNull);
  });

  test('zoom scales about the box centre and the inverse agrees', () {
    const image = Size(1000, 1000);
    final transform = const RemoteViewTransform().zoomed(
      2,
      focal: const Offset(500, 500),
      box: box,
      image: image,
    );
    expect(transform.scale, 2);
    expect(transform.viewRect(box, image).width, 2000);
    expect(
      transform.toLocal(const Offset(0.5, 0.5), box, image),
      const Offset(500, 500),
    );
    // Top-left of the box now shows the quarter point of the picture.
    expect(
      transform.toNormalized(Offset.zero, box, image),
      const Offset(0.25, 0.25),
    );
    // Round-trip for an off-centre point.
    const point = Offset(0.8, 0.3);
    final local = transform.toLocal(point, box, image);
    expect(transform.toNormalized(local, box, image), point);
  });

  test('pinch keeps the focal point under the fingers', () {
    const image = Size(1000, 1000);
    final transform = const RemoteViewTransform().zoomed(
      2,
      focal: const Offset(750, 500),
      box: box,
      image: image,
    );
    expect(
      transform.toLocal(const Offset(0.75, 0.5), box, image),
      const Offset(750, 500),
    );
    // The focal point is fixed, so pan shifted left to keep it in place.
    expect(transform.pan, const Offset(-250, 0));
  });

  test('pan clamps so the zoomed picture cannot leave a gap', () {
    const image = Size(1000, 1000);
    final transform = const RemoteViewTransform()
        .zoomed(2, focal: const Offset(500, 500), box: box, image: image)
        .pannedBy(const Offset(900, -900), box, image);
    expect(transform.pan.dx, 500);
    expect(transform.pan.dy, -500);
  });

  test('a picture still smaller than the box stays centred', () {
    const image = Size(1000, 500);
    final transform = const RemoteViewTransform()
        .zoomed(1.5, focal: const Offset(500, 500), box: box, image: image)
        .pannedBy(const Offset(300, 300), box, image);
    // Width is 1500 now, so horizontal panning is allowed; height is 750, so
    // vertical panning must stay centred.
    expect(transform.pan.dx, 250);
    expect(transform.pan.dy, 0);
  });

  test('bottomPinned puts the picture bottom on the box bottom', () {
    // Phone in landscape with the on-screen keyboard open: a wide, short box.
    const box = Size(853.33, 238.22);
    const image = Size(1920, 1080);
    final base = const RemoteViewTransform().baseRect(box, image);
    final scale = box.width / base.width;
    final transform = RemoteViewTransform(
      scale: scale,
      pan: const Offset(0, -109),
    ).bottomPinned(box, image);
    final rect = transform.viewRect(box, image);
    expect(rect.bottom, closeTo(box.height, 0.001));
    expect(rect.width, closeTo(box.width, 0.001));
    // The bottom row of the remote screen (the taskbar) is now on screen.
    final rowY = transform.toLocal(const Offset(0.5, 0.98), box, image).dy;
    expect(rowY, lessThan(box.height));
    expect(rowY, greaterThan(0));
  });

  test('pan is ignored at fit scale and reset returns identity', () {
    const image = Size(1000, 1000);
    final panned = const RemoteViewTransform().pannedBy(
      const Offset(80, 40),
      box,
      image,
    );
    expect(panned.isIdentity, isTrue);
    expect(panned.pan, Offset.zero);

    final zoomed = const RemoteViewTransform().zoomed(
      3,
      focal: const Offset(200, 200),
      box: box,
      image: image,
    );
    expect(zoomed.isIdentity, isFalse);
    expect(
      zoomed
          .zoomed(1, focal: const Offset(500, 500), box: box, image: image)
          .isIdentity,
      isTrue,
    );
  });
}
