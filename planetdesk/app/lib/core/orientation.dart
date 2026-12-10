import 'package:flutter/services.dart';

/// Orientations the app shell (device list, account, settings) allows.
/// Portrait only; the session screen switches to landscape full screen.
const appOrientations = [
  DeviceOrientation.portraitUp,
  DeviceOrientation.portraitDown,
];

Future<void> useAppOrientation() =>
    SystemChrome.setPreferredOrientations(appOrientations);
