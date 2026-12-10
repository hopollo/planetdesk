/// Firebase project settings.
///
/// Values come from `--dart-define` so the repo never carries project secrets:
///
///   flutter build apk --debug \
///     --dart-define=PD_FIREBASE_PROJECT=planetdesk-xxxxx \
///     --dart-define=PD_FIREBASE_API_KEY=AIza... \
///     --dart-define=PD_GOOGLE_CLIENT_ID=xxxx.apps.googleusercontent.com
///
/// `PD_GOOGLE_CLIENT_ID` must be a **Web application** OAuth client from the
/// same Firebase project: the Android client cannot exchange an auth code by
/// itself, while a public web client with PKCE can.
class FirebaseConfig {
  const FirebaseConfig({
    required this.projectId,
    required this.apiKey,
    required this.googleClientId,
  });

  static const _projectId = String.fromEnvironment('PD_FIREBASE_PROJECT');
  static const _apiKey = String.fromEnvironment('PD_FIREBASE_API_KEY');
  static const _googleClientId = String.fromEnvironment('PD_GOOGLE_CLIENT_ID');

  /// The redirect target handled by MainActivity's intent filter.
  static const redirectUri = 'com.hopollo.planetdesk:/oauth2redirect';

  static const instance = FirebaseConfig(
    projectId: _projectId,
    apiKey: _apiKey,
    googleClientId: _googleClientId,
  );

  final String projectId;
  final String apiKey;
  final String googleClientId;

  /// True once every piece needed for Google sign-in is present.
  bool get isConfigured =>
      projectId.isNotEmpty && apiKey.isNotEmpty && googleClientId.isNotEmpty;

  /// Human readable list of the missing pieces, for the profile screen.
  List<String> get missing => [
        if (projectId.isEmpty) 'PD_FIREBASE_PROJECT',
        if (apiKey.isEmpty) 'PD_FIREBASE_API_KEY',
        if (googleClientId.isEmpty) 'PD_GOOGLE_CLIENT_ID',
      ];

  String get identityBase => 'https://identitytoolkit.googleapis.com/v1';
  String get secureTokenBase => 'https://securetoken.googleapis.com/v1';
}
