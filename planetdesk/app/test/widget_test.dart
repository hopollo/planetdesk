import 'package:flutter/foundation.dart'
    show TargetPlatform, debugDefaultTargetPlatformOverride;
import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/core/account.dart';
import 'package:planetdesk/core/device_store.dart';
import 'package:planetdesk/core/firebase_rest.dart';
import 'package:planetdesk/core/models.dart';
import 'package:planetdesk/features/devices/devices_page.dart';
import 'package:flutter/material.dart';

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
    await DeviceStore.instance.replaceAll(const [
      Device(
        id: 'gros-pc',
        name: 'GROS-PC',
        os: 'windows',
        online: true,
        address: '192.168.1.20:47820',
      ),
    ]);
  });

  // Pump the desktop shell so the layout matches the Windows app.
  Future<void> pumpDevicesPage(WidgetTester tester) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.windows;
    try {
      await tester.pumpWidget(const MaterialApp(home: DevicesPage()));
      await tester.pumpAndSettle();
    } finally {
      // The test binding asserts all foundation debug variables are unset
      // before the test body returns, so restore this here rather than in a
      // tearDown.
      debugDefaultTargetPlatformOverride = null;
    }
  }

  testWidgets('device list renders saved hosts', (tester) async {
    await pumpDevicesPage(tester);

    expect(find.text('PlanetDesk'), findsOneWidget);
    expect(find.text('GROS-PC'), findsOneWidget);
    expect(find.text('Ready'), findsOneWidget);
    expect(find.byTooltip('Connect'), findsOneWidget);
  });

  testWidgets('signed out shows no devices, only the sign-in prompt',
      (tester) async {
    Account.instance.debugSession = null;
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    try {
      await tester.pumpWidget(const MaterialApp(home: DevicesPage()));
      await tester.pump();
    } finally {
      debugDefaultTargetPlatformOverride = null;
    }

    expect(find.text('GROS-PC'), findsNothing);
    expect(find.text('Sign in to connect'), findsOneWidget);
    expect(find.byTooltip('Search network'), findsNothing);
    expect(find.byTooltip('Add device'), findsNothing);
  });

  testWidgets('empty store shows the add-host prompt', (tester) async {
    await DeviceStore.instance.replaceAll(const []);
    await pumpDevicesPage(tester);

    expect(find.text('No hosts yet'), findsOneWidget);
  });
}
