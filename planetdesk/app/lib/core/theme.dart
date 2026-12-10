import 'package:flutter/material.dart';

/// Dark, high-contrast palette tuned for a remote-desktop overlay.
class PlanetTheme {
  static const accent = Color(0xFF4C8DFF);
  static const surface = Color(0xFF14161A);
  static const surfaceHigh = Color(0xFF1E2128);
  static const danger = Color(0xFFFF5C5C);

  static ThemeData get dark {
    final scheme = ColorScheme.fromSeed(
      seedColor: accent,
      brightness: Brightness.dark,
    ).copyWith(surface: surface);
    return ThemeData(
      useMaterial3: true,
      colorScheme: scheme,
      scaffoldBackgroundColor: surface,
      cardTheme: CardThemeData(
        color: surfaceHigh,
        elevation: 0,
        shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(14)),
      ),
      filledButtonTheme: FilledButtonThemeData(
        style: FilledButton.styleFrom(
          backgroundColor: accent,
          foregroundColor: Colors.white,
          padding: const EdgeInsets.symmetric(horizontal: 20, vertical: 14),
        ),
      ),
      fontFamily: 'Roboto',
    );
  }
}
