import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/core/firebase_rest.dart';

void main() {
  AuthSession signedIn() => AuthSession(
    uid: 'uid-1',
    idToken: 'old-id',
    refreshToken: 'old-refresh',
    expiresAt: DateTime.now().subtract(const Duration(minutes: 5)),
    email: 'user@example.com',
    displayName: 'User',
  );

  test('token refresh drops nothing but the tokens', () {
    final before = signedIn();
    final after = before.copyWith(
      idToken: 'new-id',
      refreshToken: 'new-refresh',
      expiresAt: DateTime.now().add(const Duration(hours: 1)),
    );

    expect(after.uid, 'uid-1');
    expect(after.idToken, 'new-id');
    expect(after.refreshToken, 'new-refresh');
    // The profile is what keeps a refreshed session from looking like a
    // leftover guest, which the next start would delete.
    expect(after.email, 'user@example.com');
    expect(after.displayName, 'User');
    expect(after.isGuest, isFalse);
    expect(after.isExpired, isFalse);
  });

  test('a persisted refreshed session still restores as signed in', () {
    final restored = AuthSession.fromJson(
      signedIn()
          .copyWith(
            idToken: 'new-id',
            expiresAt: DateTime.now().add(const Duration(hours: 1)),
          )
          .toJson(),
    );

    expect(restored.isGuest, isFalse);
    expect(restored.email, 'user@example.com');
  });

  test('a session with no email counts as a guest', () {
    final guest = AuthSession(
      uid: 'uid-2',
      idToken: 'id',
      refreshToken: 'refresh',
      expiresAt: DateTime.now().add(const Duration(hours: 1)),
    );
    expect(guest.isGuest, isTrue);
  });
}
