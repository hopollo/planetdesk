import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_localizations/flutter_localizations.dart';

import 'core/account.dart';
import 'core/device_sync.dart';
import 'core/native_client.dart';
import 'core/orientation.dart';
import 'core/theme.dart';
import 'features/devices/devices_page.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  await useAppOrientation();
  // Restore the saved account before the first frame so the device list can
  // show the signed-in state immediately.
  await Account.instance.load();
  // Follow the account's relay device list for as long as the app runs. The
  // call returns immediately; the socket lives in the native client.
  unawaited(DeviceSync.instance.attach());
  // The host shows this name in its session card.
  await NativeSession.loadDeviceName();
  runApp(const PlanetDeskApp());
}

class PlanetDeskApp extends StatelessWidget {
  const PlanetDeskApp({super.key});

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'PlanetDesk',
      debugShowCheckedModeBanner: false,
      theme: PlanetTheme.dark,
      // The desktop shell carries its own French/English copy. Declaring both
      // locales lets Localizations resolve the platform language; Android's
      // existing screens do not read these strings.
      supportedLocales: const [Locale('en'), Locale('fr')],
      // Without these, a French device gets no Material strings and every
      // AppBar/menu throws "No MaterialLocalizations found".
      localizationsDelegates: GlobalMaterialLocalizations.delegates,
      home: const DevicesPage(),
    );
  }
}
