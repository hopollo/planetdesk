import 'package:flutter/foundation.dart'
    show TargetPlatform, debugDefaultTargetPlatformOverride;
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/core/account.dart';
import 'package:planetdesk/core/device_store.dart';
import 'package:planetdesk/core/firebase_rest.dart';
import 'package:planetdesk/core/models.dart';
import 'package:planetdesk/features/devices/devices_page.dart';

const _host = Device(
  id: 'gros-pc',
  name: 'GROS-PC',
  os: 'windows',
  online: true,
  address: '192.168.1.20:47820',
);

void main() {
  setUp(() async {
    Account.instance.debugSession = AuthSession(
      uid: 'u1',
      idToken: 't',
      refreshToken: 'r',
      expiresAt: DateTime.now().add(const Duration(hours: 1)),
      email: 'me@example.com',
    );
    DeviceStore.instance.memoryOnly = true;
    await DeviceStore.instance.replaceAll(const [_host]);
  });

  void useDesktopSurface(WidgetTester tester) {
    tester.view.physicalSize = const Size(1280, 800);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
  }

  testWidgets('desktop home shows the sidebar', (tester) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.windows;
    try {
      useDesktopSurface(tester);
      await tester.pumpWidget(const MaterialApp(home: DevicesPage()));
      await tester.pumpAndSettle();

      expect(find.text('PlanetDesk'), findsOneWidget);
      expect(find.text('REMOTE ACCESS'), findsOneWidget);
      expect(find.text('All devices'), findsWidgets);
      expect(find.text("This account's devices"), findsOneWidget);
      expect(find.text('REMOTE ASSISTANCE'), findsOneWidget);
      expect(find.text('GROS-PC'), findsOneWidget);
      expect(find.text('Access desktop'), findsOneWidget);
    } finally {
      debugDefaultTargetPlatformOverride = null;
    }
  });

  testWidgets('account section filters devices linked to the account', (
    tester,
  ) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.windows;
    try {
      useDesktopSurface(tester);
      await tester.pumpWidget(const MaterialApp(home: DevicesPage()));
      await tester.pumpAndSettle();

      await tester.tap(find.text("This account's devices"));
      await tester.pumpAndSettle();

      // The seeded host is a LAN device, so the account view is empty.
      expect(find.text('GROS-PC'), findsNothing);
      expect(
        find.textContaining('No devices linked to this account yet'),
        findsOneWidget,
      );
    } finally {
      debugDefaultTargetPlatformOverride = null;
    }
  });
}
