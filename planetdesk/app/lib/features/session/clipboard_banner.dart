import 'package:flutter/material.dart';

/// Tells the user something was copied on the PC, then leaves by itself.
///
/// Flutter keeps a snack bar with an action on screen until it is tapped,
/// whatever its duration, so `persist: false` is required here.
void showClipboardBanner(
  ScaffoldMessengerState messenger,
  String message, {
  VoidCallback? onCopy,
}) {
  // Only the newest copy matters: do not queue banners one after another.
  messenger.hideCurrentSnackBar();
  messenger.showSnackBar(
    SnackBar(
      content: Text(message),
      duration: const Duration(seconds: 5),
      persist: false,
      action: onCopy == null
          ? null
          : SnackBarAction(label: 'Copy', onPressed: onCopy),
    ),
  );
}
