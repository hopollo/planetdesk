import 'dart:convert';
import 'dart:io';

/// Thin Firebase Auth client built on the public REST APIs.
///
/// The official FlutterFire plugins need Windows symlink support at build time
/// (Developer Mode), so this speaks to identitytoolkit and securetoken
/// directly. Everything is HTTPS + JSON, which also keeps the Android build
/// plugin-free. There is no Firestore here: the relay owns the device list, so
/// the app only needs an ID token.
class FirebaseRest {
  FirebaseRest(this.projectId, this.apiKey);

  final String projectId;
  final String apiKey;

  static final HttpClient _client = HttpClient()
    ..connectionTimeout = const Duration(seconds: 20);

  Uri _identity(String path) =>
      Uri.parse('https://identitytoolkit.googleapis.com/v1/$path');

  Uri _token(String path) => Uri.parse('https://securetoken.googleapis.com/v1/$path');

  Future<Map<String, dynamic>> _send(
    String method,
    Uri uri, {
    Map<String, dynamic>? body,
    String? bearer,
  }) async {
    final request = await _client.openUrl(method, uri);
    request.headers.contentType = ContentType.json;
    if (bearer != null && bearer.isNotEmpty) {
      request.headers.set(HttpHeaders.authorizationHeader, 'Bearer $bearer');
    }
    // Writing a body on a GET makes HttpClient throw "Content size exceeds
    // specified contentLength" (it expects zero bytes), so only send one when
    // the caller actually has a payload.
    if (body != null) {
      final encoded = utf8.encode(jsonEncode(body));
      request.headers.contentLength = encoded.length;
      request.add(encoded);
    } else {
      request.headers.contentLength = 0;
    }
    final response = await request.close();
    final text = await response.transform(utf8.decoder).join();
    final decoded = text.isEmpty
        ? <String, dynamic>{}
        : jsonDecode(text) as Map<String, dynamic>;
    if (response.statusCode >= 400) {
      final error = (decoded['error'] as Map?)?.cast<String, dynamic>();
      final message = error?['message'] as String? ?? 'HTTP ${response.statusCode}';
      throw FirebaseException(message, response.statusCode);
    }
    return decoded;
  }

  Future<AuthSession> signInWithEmail(String email, String password) async {
    final json = await _send(
      'POST',
      _identity('accounts:signInWithPassword?key=$apiKey'),
      body: {
        'email': email,
        'password': password,
        'returnSecureToken': true,
      },
    );
    return AuthSession.fromIdentity(json);
  }

  Future<AuthSession> signUpWithEmail(String email, String password) async {
    final json = await _send(
      'POST',
      _identity('accounts:signUp?key=$apiKey'),
      body: {
        'email': email,
        'password': password,
        'returnSecureToken': true,
      },
    );
    return AuthSession.fromIdentity(json);
  }

  /// Exchanges a Google OAuth access/id token for a Firebase session.
  Future<AuthSession> signInWithGoogleIdToken(String idToken) async {
    final json = await _send(
      'POST',
      _identity('accounts:signInWithIdp?key=$apiKey'),
      body: {
        'postBody': 'id_token=$idToken&providerId=google.com',
        'requestUri': 'http://localhost',
        'returnIdpCredential': true,
        'returnSecureToken': true,
      },
    );
    return AuthSession.fromIdentity(json);
  }

  /// Refreshes an expired ID token using the long-lived refresh token.
  Future<AuthSession> refresh(String refreshToken) async {
    final json = await _send(
      'POST',
      _token('token?key=$apiKey'),
      body: {
        'grant_type': 'refresh_token',
        'refresh_token': refreshToken,
      },
    );
    return AuthSession(
      uid: json['user_id'] as String,
      idToken: json['id_token'] as String,
      refreshToken: json['refresh_token'] as String,
      expiresAt: DateTime.now().add(
        Duration(seconds: int.tryParse('${json['expires_in']}') ?? 3600),
      ),
      email: null,
    );
  }

}

class FirebaseException implements Exception {
  FirebaseException(this.message, this.status);

  final String message;
  final int? status;

  @override
  String toString() => message;
}

/// A signed-in Firebase user plus the tokens needed to call the APIs.
class AuthSession {
  AuthSession({
    required this.uid,
    required this.idToken,
    required this.refreshToken,
    required this.expiresAt,
    this.email,
    this.displayName,
  });

  factory AuthSession.fromIdentity(Map<String, dynamic> json) => AuthSession(
        uid: json['localId'] as String,
        idToken: json['idToken'] as String,
        refreshToken: json['refreshToken'] as String,
        expiresAt: DateTime.now().add(
          Duration(seconds: int.tryParse('${json['expiresIn']}') ?? 3600),
        ),
        email: json['email'] as String?,
        displayName: json['displayName'] as String?,
      );

  final String uid;
  final String idToken;
  final String refreshToken;
  final DateTime expiresAt;
  final String? email;
  final String? displayName;

  bool get isExpired =>
      DateTime.now().isAfter(expiresAt.subtract(const Duration(minutes: 2)));

  /// A guest (anonymous) Firebase user has no email. Guests are not
  /// supported: a host only trusts controllers on its own account.
  bool get isGuest => email == null || email!.isEmpty;

  Map<String, dynamic> toJson() => {
        'uid': uid,
        'idToken': idToken,
        'refreshToken': refreshToken,
        'expiresAt': expiresAt.toIso8601String(),
        if (email != null) 'email': email,
        if (displayName != null) 'displayName': displayName,
      };

  factory AuthSession.fromJson(Map<String, dynamic> json) => AuthSession(
        uid: json['uid'] as String,
        idToken: json['idToken'] as String,
        refreshToken: json['refreshToken'] as String,
        expiresAt: DateTime.parse(json['expiresAt'] as String),
        email: json['email'] as String?,
        displayName: json['displayName'] as String?,
      );

  AuthSession copyWith({String? idToken, String? refreshToken, DateTime? expiresAt}) =>
      AuthSession(
        uid: uid,
        idToken: idToken ?? this.idToken,
        refreshToken: refreshToken ?? this.refreshToken,
        expiresAt: expiresAt ?? this.expiresAt,
        email: email,
        displayName: displayName,
      );
}
