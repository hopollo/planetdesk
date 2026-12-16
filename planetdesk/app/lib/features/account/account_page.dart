import 'package:flutter/material.dart';
import 'package:package_info_plus/package_info_plus.dart';

import '../../core/account.dart';
import '../../core/device_sync.dart';
import '../../core/theme.dart';

/// Account tab: Google / email sign-in plus the relay device list.
class AccountPage extends StatefulWidget {
  const AccountPage({super.key});

  @override
  State<AccountPage> createState() => _AccountPageState();
}

class _AccountPageState extends State<AccountPage> {
  /// Only Google sign-in is offered for now; flip to bring email back.
  static const _emailSignInEnabled = false;
  final _account = Account.instance;
  final _email = TextEditingController();
  final _password = TextEditingController();
  bool _createAccount = false;
  String? _syncMessage;
  late bool _wasSignedIn = _account.signedIn;

  @override
  void initState() {
    super.initState();
    _account.addListener(_refresh);
  }

  @override
  void dispose() {
    _account.removeListener(_refresh);
    _email.dispose();
    _password.dispose();
    super.dispose();
  }

  void _refresh() {
    if (!mounted) return;
    final justSignedIn = _account.signedIn && !_wasSignedIn;
    _wasSignedIn = _account.signedIn;
    setState(() {});
    if (justSignedIn) _returnToDevices();
  }

  /// After a fresh sign-in, load the account's PCs and go back to the list
  /// so the user does not have to navigate back by hand.
  Future<void> _returnToDevices() async {
    try {
      await DeviceSync.instance.refresh();
    } catch (e) {
      debugPrint('device list refresh after sign-in failed: $e');
    }
    if (!mounted) return;
    final nav = Navigator.of(context);
    if (nav.canPop()) nav.pop();
  }

  Future<void> _syncNow() async {
    if (!mounted) return;
    setState(() => _syncMessage = 'Refreshing…');
    try {
      await DeviceSync.instance.refresh();
      if (!mounted) return;
      setState(() => _syncMessage = 'Device list refreshed');
    } catch (e) {
      if (!mounted) return;
      debugPrint('device list refresh failed: $e');
      setState(
        () => _syncMessage =
            'Refresh failed. Check your connection and try again.',
      );
    }
  }

  /// Signs in and drops the typed password as soon as it is no longer needed:
  /// leaving it in the controller keeps the secret in memory for the whole app
  /// run and pre-fills the next sign-in.
  Future<void> _submitEmail() async {
    final account = _account;
    if (account.busy) return;
    await account.signInWithEmail(
      _email.text.trim(),
      _password.text,
      create: _createAccount,
    );
    if (account.signedIn) _password.clear();
  }

  @override
  Widget build(BuildContext context) {
    final account = _account;
    return Scaffold(
      appBar: AppBar(title: const Text('Account')),
      body: Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 520),
          child: ListView(
            padding: const EdgeInsets.all(20),
            children: [
              _StatusCard(account: account),
              const SizedBox(height: 16),
              if (!account.configured) _ConfigHint(account: account),
              if (account.configured && !account.signedIn) ...[
                FilledButton.icon(
                  onPressed: account.busy
                      ? null
                      : () => account.signInWithGoogle(),
                  icon: const Icon(Icons.g_mobiledata, size: 26),
                  label: const Text('Continue with Google'),
                ),
                if (_emailSignInEnabled) ...[
                  const SizedBox(height: 24),
                  _EmailForm(
                    email: _email,
                    password: _password,
                    create: _createAccount,
                    busy: account.busy,
                    onToggleMode: () =>
                        setState(() => _createAccount = !_createAccount),
                    onSubmit: _submitEmail,
                  ),
                ],
              ],
              if (account.signedIn) ...[
                const SizedBox(height: 8),
                FilledButton.tonalIcon(
                  onPressed: _syncNow,
                  icon: const Icon(Icons.sync),
                  label: const Text('Refresh device list'),
                ),
                if (_syncMessage != null) ...[
                  const SizedBox(height: 8),
                  Text(_syncMessage!, style: const TextStyle(fontSize: 12)),
                ],
                const SizedBox(height: 8),
                OutlinedButton.icon(
                  onPressed: () => account.signOut(),
                  icon: const Icon(Icons.logout),
                  label: const Text('Sign out'),
                ),
              ],
              if (account.error != null) ...[
                const SizedBox(height: 16),
                Text(
                  account.error!,
                  style: const TextStyle(
                    color: PlanetTheme.danger,
                    fontSize: 12,
                  ),
                ),
              ],
              const SizedBox(height: 24),
              const Text(
                'Sign in with the same account as your PC. Only phones on '
                'that account can see and control it.',
                style: TextStyle(fontSize: 12, color: Colors.white54),
              ),
              const SizedBox(height: 16),
              FutureBuilder<PackageInfo>(
                future: PackageInfo.fromPlatform(),
                builder: (context, snap) => Text(
                  snap.hasData
                      ? 'PlanetDesk ${snap.data!.version} (${snap.data!.buildNumber})'
                      : '',
                  textAlign: TextAlign.center,
                  style: const TextStyle(fontSize: 11, color: Colors.white38),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _StatusCard extends StatelessWidget {
  const _StatusCard({required this.account});

  final Account account;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.all(16),
      decoration: BoxDecoration(
        color: PlanetTheme.surface,
        borderRadius: BorderRadius.circular(14),
      ),
      child: Row(
        children: [
          CircleAvatar(
            radius: 22,
            backgroundColor: PlanetTheme.accent.withValues(alpha: 0.2),
            child: Icon(
              account.signedIn ? Icons.person : Icons.person_off,
              color: PlanetTheme.accent,
            ),
          ),
          const SizedBox(width: 14),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  account.label,
                  style: const TextStyle(fontWeight: FontWeight.w600),
                ),
                const SizedBox(height: 2),
                Text(
                  account.signedIn
                      ? 'Devices sync between your phones'
                      : 'Sign in to see and control your PCs',
                  style: const TextStyle(fontSize: 12, color: Colors.white54),
                ),
              ],
            ),
          ),
          if (account.busy)
            const SizedBox(
              width: 18,
              height: 18,
              child: CircularProgressIndicator(strokeWidth: 2),
            ),
        ],
      ),
    );
  }
}

class _ConfigHint extends StatelessWidget {
  const _ConfigHint({required this.account});

  final Account account;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(
        color: PlanetTheme.surfaceHigh,
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: Colors.white12),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          const Text('Firebase not configured'),
          const SizedBox(height: 6),
          Text(
            'Pass these with --dart-define (see docs/firebase-setup.md):\n'
            '${account.missingConfig.join(', ')}',
            style: const TextStyle(fontSize: 12, color: Colors.white54),
          ),
        ],
      ),
    );
  }
}

class _EmailForm extends StatelessWidget {
  const _EmailForm({
    required this.email,
    required this.password,
    required this.create,
    required this.busy,
    required this.onToggleMode,
    required this.onSubmit,
  });

  final TextEditingController email;
  final TextEditingController password;
  final bool create;
  final bool busy;
  final VoidCallback onToggleMode;
  final VoidCallback onSubmit;

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        TextField(
          controller: email,
          keyboardType: TextInputType.emailAddress,
          autofillHints: const [AutofillHints.email],
          decoration: const InputDecoration(labelText: 'Email'),
        ),
        const SizedBox(height: 10),
        TextField(
          controller: password,
          obscureText: true,
          autocorrect: false,
          enableSuggestions: false,
          autofillHints: const [AutofillHints.password],
          decoration: const InputDecoration(labelText: 'Password'),
        ),
        const SizedBox(height: 12),
        FilledButton(
          onPressed: busy ? null : onSubmit,
          child: Text(create ? 'Create account' : 'Sign in with email'),
        ),
        TextButton(
          onPressed: onToggleMode,
          child: Text(
            create ? 'I already have an account' : 'Create an account instead',
          ),
        ),
      ],
    );
  }
}
