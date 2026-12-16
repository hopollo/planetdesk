import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

import 'firebase_config.dart';
import 'firebase_rest.dart';

/// Account state shared by the whole app.
///
/// A real account (Google or email) is required to control a PC: the host only
/// accepts controllers signed into its own account. There is no guest mode.
class Account extends ChangeNotifier {
  Account._();

  static final Account instance = Account._();

  static const _channel = MethodChannel('planetdesk/auth');

  AuthSession? _session;
  String? _error;
  bool _busy = false;

  AuthSession? get session => _session;
  String? get error => _error;
  bool get busy => _busy;
  bool get signedIn => _session != null;
  bool get configured => FirebaseConfig.instance.isConfigured;
  List<String> get missingConfig => FirebaseConfig.instance.missing;

  /// Lets widget tests act as a signed-in (or signed-out) user.
  @visibleForTesting
  set debugSession(AuthSession? session) {
    _session = session;
    notifyListeners();
  }

  String get label {
    final s = _session;
    if (s == null) return 'Not signed in';
    if (s.email != null && s.email!.isNotEmpty) return s.email!;
    return s.displayName ?? 'Signed in';
  }

  FirebaseRest get rest =>
      FirebaseRest(
        FirebaseConfig.instance.projectId,
        FirebaseConfig.instance.apiKey,
      );

  File? _cachedFile;

  /// Where the session is persisted. On Android the app-private directory comes
  /// from the platform channel, so the path never depends on the package name.
  Future<File> _file() async {
    final cached = _cachedFile;
    if (cached != null) return cached;
    var dir = '';
    if (Platform.isAndroid) {
      try {
        dir = await _filesChannel.invokeMethod<String>('filesDir') ?? '';
      } catch (_) {
        dir = '';
      }
    }
    if (dir.isEmpty) {
      dir = Platform.isAndroid || Platform.isIOS
          ? Directory.systemTemp.path
          : '${Platform.environment['APPDATA'] ?? '.'}\\PlanetDesk';
    }
    final file = File('$dir${Platform.pathSeparator}account.json');
    _cachedFile = file;
    return file;
  }

  static const _filesChannel = MethodChannel('planetdesk/files');

  /// Restores the persisted session, refreshing it when the token is stale.
  Future<void> load() async {
    if (!configured) return;
    try {
      final file = await _file();
      if (!await file.exists()) return;
      final json = jsonDecode(await file.readAsString()) as Map<String, dynamic>;
      var session = AuthSession.fromJson(json);
      if (session.isGuest) {
        // Left over from the removed guest mode: forget it.
        await file.delete();
        return;
      }
      if (session.isExpired) {
        session = await _refreshed(session);
      }
      _session = session;
      notifyListeners();
    } catch (e) {
      _error = 'session restore failed: ${_friendly(e)}';
      notifyListeners();
    }
  }

  /// Turns Firebase's error codes into something a user can act on.
  static String _friendly(Object e) {
    if (e is PlatformException) {
      switch (e.code) {
        case 'no_client_id':
          return 'Google sign-in needs PD_GOOGLE_CLIENT_ID (Web client ID).';
        case 'no_id_token':
          return 'Google did not return an ID token. Check the SHA-1 in Firebase.';
        case 'google_sign_in':
          return 'Google sign-in failed: ${e.message ?? e.code}';
        case 'sign_in_failed':
          return 'Google sign-in failed. If this build is new, add its SHA-1 to '
              'the Firebase Android app (tools\\firebase-config.mjs --sha1).';
      }
      return e.message ?? e.code;
    }
    final text = '$e';
    if (text.contains('API key not valid')) {
      return 'PD_FIREBASE_API_KEY is not valid for this project.';
    }
    if (text.contains('CONFIGURATION_NOT_FOUND')) {
      return 'This Firebase project has no Identity Toolkit configuration; '
          'enable Google sign-in in the console.';
    }
    if (text.contains('OPERATION_NOT_ALLOWED')) {
      return 'That sign-in method is disabled in the Firebase console.';
    }
    if (text.contains('INVALID_IDP_RESPONSE') || text.contains('INVALID_ID_TOKEN')) {
      return 'Google rejected the token. The SHA-1 of this build is probably not '
          'registered, or the Web client ID belongs to another project.';
    }
    if (text.contains('EMAIL_EXISTS')) return 'That email already has an account.';
    if (text.contains('EMAIL_NOT_FOUND') || text.contains('INVALID_PASSWORD')) {
      return 'Wrong email or password.';
    }
    if (text.contains('WEAK_PASSWORD')) return 'Use at least 6 characters.';
    if (text.contains('TOKEN_EXPIRED') || text.contains('USER_DISABLED')) {
      return 'The session expired; sign in again.';
    }
    // Unknown failures can carry URLs or server internals: log, never show.
    debugPrint('account error: $text');
    return 'Sign-in failed. Check your connection and try again.';
  }

  Future<void> signInWithGoogle() async {
    if (!configured) {
      _error = 'Firebase is not configured (${missingConfig.join(', ')})';
      notifyListeners();
      return;
    }
    await _guard(() async {
      final result = await _channel.invokeMapMethod<String, Object?>(
        'signInWithGoogle',
        {'webClientId': FirebaseConfig.instance.googleClientId},
      );
      final idToken = result?['idToken'] as String?;
      if (idToken == null || idToken.isEmpty) {
        throw StateError('Google returned no ID token');
      }
      await _apply(await rest.signInWithGoogleIdToken(idToken));
    });
  }

  Future<void> signInWithEmail(String email, String password, {bool create = false}) async {
    if (!configured) {
      _error = 'Firebase is not configured (${missingConfig.join(', ')})';
      notifyListeners();
      return;
    }
    await _guard(() async {
      final rest = this.rest;
      final session = create
          ? await rest.signUpWithEmail(email, password)
          : await rest.signInWithEmail(email, password);
      await _apply(session);
    });
  }

  Future<void> signOut() async {
    _session = null;
    notifyListeners();
    // Also drop the Google account so the chooser appears next time.
    try {
      await _channel.invokeMethod<bool>('signOut');
    } catch (_) {
      // Not signed in through Google, or no native side.
    }
    try {
      final file = await _file();
      if (await file.exists()) await file.delete();
    } catch (_) {
      // Best effort.
    }
  }

  /// Exchanges the refresh token for a fresh ID token.
  ///
  /// Firebase's refresh response carries no profile fields, so they are copied
  /// from [session]. Losing the email would make the refreshed session look
  /// like a leftover guest, and the next start would delete it and sign the
  /// user out.
  Future<AuthSession> _refreshed(AuthSession session) async {
    final fresh = await rest.refresh(session.refreshToken);
    return session.copyWith(
      idToken: fresh.idToken,
      refreshToken: fresh.refreshToken,
      expiresAt: fresh.expiresAt,
    );
  }

  /// A valid ID token, refreshing in place when it is close to expiring.
  ///
  /// [forceRefresh] fetches a new token even if the cached one still looks
  /// valid, for when the host or relay has already rejected it.
  Future<String?> idToken({bool forceRefresh = false}) async {
    final session = _session;
    if (session == null) return null;
    if (!forceRefresh && !session.isExpired) return session.idToken;
    try {
      final fresh = await _refreshed(session);
      await _apply(fresh);
      return fresh.idToken;
    } catch (e) {
      debugPrint('token refresh failed: $e');
      _error = 'Your session could not be refreshed. Check your connection or sign in again.';
      notifyListeners();
      return null;
    }
  }

  Future<void> _apply(AuthSession session) async {
    _session = session;
    _error = null;
    notifyListeners();
    try {
      final file = await _file();
      await file.parent.create(recursive: true);
      await file.writeAsString(jsonEncode(session.toJson()), flush: true);
    } catch (_) {
      // Persisting is optional; the session still works this run.
    }
  }

  Future<void> _guard(Future<void> Function() body) async {
    _busy = true;
    _error = null;
    notifyListeners();
    try {
      await body();
    } catch (e) {
      _error = _friendly(e);
    } finally {
      _busy = false;
      notifyListeners();
    }
  }
}
