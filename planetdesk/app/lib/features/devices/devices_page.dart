import 'package:flutter/foundation.dart' show defaultTargetPlatform, kIsWeb;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../../core/account.dart';
import '../../core/device_store.dart';
import '../../core/device_sync.dart';
import '../../core/models.dart';
import '../../core/theme.dart';
import '../account/account_page.dart';
import '../session/session_page.dart';
import 'desktop_devices_view.dart';
import 'wake.dart';

/// Device list: the hosts this controller knows about, with status pills and a
/// one-tap way into a session.
class DevicesPage extends StatefulWidget {
  const DevicesPage({super.key});

  @override
  State<DevicesPage> createState() => _DevicesPageState();
}

class _DevicesPageState extends State<DevicesPage> {
  final DeviceStore _store = DeviceStore.instance;
  bool _refreshing = false;

  /// Windows, macOS and Linux get the desktop shell. Android
  /// keeps the touch-first list below.
  static bool get _desktop =>
      !kIsWeb &&
      (defaultTargetPlatform == TargetPlatform.windows ||
          defaultTargetPlatform == TargetPlatform.linux ||
          defaultTargetPlatform == TargetPlatform.macOS);

  @override
  void initState() {
    super.initState();
    _store.addListener(_onStoreChanged);
    Account.instance.addListener(_onStoreChanged);
    // The relay pushes the account list on every change, so the page only has
    // to load the persisted store.
    _store.load();
  }

  /// Asks the relay for the account list again. The account is the only
  /// source of PCs.
  Future<void> _refresh() async {
    if (_refreshing) return;
    if (!Account.instance.signedIn) return;
    setState(() => _refreshing = true);
    try {
      await DeviceSync.instance.refresh();
    } catch (e) {
      debugPrint('device refresh failed: $e');
    } finally {
      if (mounted) setState(() => _refreshing = false);
    }
  }

  @override
  void dispose() {
    _store.removeListener(_onStoreChanged);
    Account.instance.removeListener(_onStoreChanged);
    super.dispose();
  }

  void _onStoreChanged() {
    if (!mounted) return;
    setState(() {});
  }

  @override
  Widget build(BuildContext context) {
    if (_desktop) {
      return DesktopDevicesView(
        devices: Account.instance.signedIn ? _store.devices : const <Device>[],
        scanning: _refreshing,
        onRefresh: _refresh,
        onAccount: () => _openAccount(context),
        onOpen: _openSession,
        onAssist: _openAssistSession,
        onRemove: _removeDevice,
      );
    }
    // Signed out, nothing is shown: a PC only accepts controllers on its
    // account, so listing anything else would be useless.
    final signedIn = Account.instance.signedIn;
    final devices = signedIn ? _store.devices : const <Device>[];
    final online = devices.where((d) => d.online).length;
    return Scaffold(
      appBar: AppBar(
        title: Row(
          children: [
            ClipRRect(
              borderRadius: BorderRadius.circular(7),
              child: Image.asset(
                'assets/logo.png',
                width: 28,
                height: 28,
                filterQuality: FilterQuality.medium,
              ),
            ),
            const SizedBox(width: 10),
            const Text('PlanetDesk'),
          ],
        ),
        backgroundColor: Colors.transparent,
        actions: [
          IconButton(
            tooltip: 'Account',
            onPressed: () => Navigator.of(context).push(
              MaterialPageRoute<void>(builder: (_) => const AccountPage()),
            ),
            icon: Icon(
              Account.instance.signedIn ? Icons.person : Icons.person_outline,
            ),
          ),
          if (signedIn) ...[
            IconButton(
              tooltip: 'Refresh',
              onPressed: _refreshing ? null : _refresh,
              icon: _refreshing
                  ? const SizedBox(
                      width: 18,
                      height: 18,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : const Icon(Icons.refresh),
            ),
          ],
          const SizedBox(width: 8),
        ],
      ),
      // SafeArea keeps cards clear of the landscape navigation bar.
      body: SafeArea(
        top: false,
        child: Center(
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 900),
            child: ListView(
              padding: const EdgeInsets.all(20),
              children: [
                const _Banner(),
                const SizedBox(height: 18),
                Row(
                  children: [
                    Text(
                      'My devices',
                      style: Theme.of(context).textTheme.titleMedium,
                    ),
                    const SizedBox(width: 10),
                    Container(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 8,
                        vertical: 2,
                      ),
                      decoration: BoxDecoration(
                        color: PlanetTheme.accent.withValues(alpha: 0.18),
                        borderRadius: BorderRadius.circular(999),
                      ),
                      child: Text(
                        'Online $online',
                        style: const TextStyle(
                          fontSize: 11,
                          color: PlanetTheme.accent,
                        ),
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 12),
                if (!signedIn) ...[
                  Card(
                    child: ListTile(
                      leading: const Icon(Icons.lock_outline),
                      title: const Text('Sign in to connect'),
                      subtitle: const Text(
                        'Use the same account as your PC to see and control it.',
                      ),
                      trailing: const Icon(Icons.chevron_right),
                      onTap: () => Navigator.of(context).push(
                        MaterialPageRoute<void>(
                          builder: (_) => const AccountPage(),
                        ),
                      ),
                    ),
                  ),
                  const SizedBox(height: 12),
                ],
                if (!signedIn)
                  const SizedBox.shrink()
                else if (devices.isEmpty)
                  const _EmptyState()
                else
                  for (final d in devices) ...[
                    _DeviceTile(
                      device: d,
                      onRemove: () => _removeDevice(d),
                      onRename: () => _renameDevice(d),
                    ),
                    const SizedBox(height: 12),
                  ],
                const SizedBox(height: 8),
                const _PcDownload(),
              ],
            ),
          ),
        ),
      ),
    );
  }

  void _openAccount(BuildContext context) {
    Navigator.of(
      context,
    ).push(MaterialPageRoute<void>(builder: (_) => const AccountPage()));
  }

  void _openSession(Device device, SessionTool tool) {
    debugPrint('PD desktop open ${device.address} tool=$tool');
    Navigator.of(context).push(
      MaterialPageRoute<void>(
        builder: (_) => SessionPage(device: device, initialTool: tool),
      ),
    );
  }

  /// Assistance is addressed by the host's own ID, not by an account entry or
  /// an IP the helper had to type. The session starts with no address and the
  /// native relay rendezvous finds the host by ID.
  void _openAssistSession(String deviceId, String code) {
    final device = Device(
      id: deviceId,
      name: 'PC',
      os: 'windows',
      online: true,
      address: '',
    );
    Navigator.of(context).push(
      MaterialPageRoute<void>(
        builder: (_) => SessionPage(
          device: device,
          assistDeviceId: deviceId,
          assistCode: code,
        ),
      ),
    );
  }

  /// A cloud PC is removed from the account registry; the pushed list then
  /// drops it here.
  Future<void> _removeDevice(Device device) async {
    final relayId = device.relayId;
    if (relayId != null) {
      DeviceSync.instance.forget(relayId);
      return;
    }
    await _store.remove(device.id);
  }

  /// A rename travels to the relay, which renames the registry entry and
  /// pushes the new list; the local row is not edited optimistically.
  Future<void> _renameDevice(Device device) async {
    final relayId = device.relayId;
    if (relayId == null) return;
    final controller = TextEditingController(text: device.name);
    final name = await showDialog<String>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Rename this PC'),
        content: TextField(
          controller: controller,
          autofocus: true,
          maxLength: 64,
          decoration: const InputDecoration(labelText: 'Name'),
          onSubmitted: (value) => Navigator.pop(ctx, value),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(ctx),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(ctx, controller.text),
            child: const Text('Rename'),
          ),
        ],
      ),
    );
    controller.dispose();
    final trimmed = name?.trim() ?? '';
    if (trimmed.isEmpty || trimmed == device.name) return;
    DeviceSync.instance.rename(relayId, trimmed);
  }
}

class _PcDownload extends StatelessWidget {
  const _PcDownload();

  static const url = 'https://www.hopollo.fr/planetdesk';
  static const _channel = MethodChannel('planetdesk/device');

  Future<void> _open(BuildContext context) async {
    final messenger = ScaffoldMessenger.of(context);
    try {
      await _channel.invokeMethod<void>('openUrl', {'url': url});
    } catch (_) {
      messenger.showSnackBar(
        const SnackBar(content: Text('Open $url on your PC')),
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    return Card(
      key: const Key('pc-download'),
      child: ListTile(
        leading: const Icon(Icons.download_for_offline_outlined),
        title: const Text('Get PlanetDesk for PC'),
        subtitle: const Text('hopollo.fr/planetdesk'),
        trailing: const Icon(Icons.open_in_new, size: 18),
        onTap: () => _open(context),
      ),
    );
  }
}

class _EmptyState extends StatelessWidget {
  const _EmptyState();

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.symmetric(vertical: 36, horizontal: 20),
      decoration: BoxDecoration(
        color: PlanetTheme.surface,
        borderRadius: BorderRadius.circular(16),
      ),
      child: Column(
        children: [
          const Icon(Icons.devices_other, size: 40, color: Colors.white38),
          const SizedBox(height: 12),
          const Text('No hosts yet'),
          const SizedBox(height: 6),
          const Text(
            'Sign in on the PC with the same account to see it here.',
            textAlign: TextAlign.center,
            style: TextStyle(fontSize: 12, color: Colors.white54),
          ),
        ],
      ),
    );
  }
}

class _Banner extends StatelessWidget {
  const _Banner();

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.all(18),
      decoration: BoxDecoration(
        borderRadius: BorderRadius.circular(16),
        gradient: const LinearGradient(
          colors: [Color(0xFF1B3A6B), Color(0xFF14161A)],
        ),
      ),
      child: Row(
        children: [
          const Icon(Icons.public, size: 32, color: PlanetTheme.accent),
          const SizedBox(width: 14),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  'Your desktop, anywhere',
                  style: Theme.of(context).textTheme.titleMedium,
                ),
                const SizedBox(height: 4),
                Text(
                  'Low-latency streaming with touch, keyboard and gamepad control.',
                  style: Theme.of(
                    context,
                  ).textTheme.bodySmall?.copyWith(color: Colors.white70),
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}

class _DeviceTile extends StatelessWidget {
  const _DeviceTile({
    required this.device,
    required this.onRemove,
    required this.onRename,
  });

  final Device device;
  final VoidCallback onRemove;
  final VoidCallback onRename;

  @override
  Widget build(BuildContext context) {
    final icon = switch (device.icon) {
      IconLike.desktop => Icons.desktop_windows,
      IconLike.laptop => Icons.laptop_mac,
      IconLike.phone => Icons.smartphone,
      IconLike.device => Icons.devices,
    };
    return Card(
      child: InkWell(
        borderRadius: BorderRadius.circular(12),
        onTap: device.online
            ? () {
                debugPrint('PD tile tap ${device.address}');
                Navigator.of(context).push(
                  MaterialPageRoute<void>(
                    builder: (_) => SessionPage(device: device),
                  ),
                );
              }
            : null,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
          child: Row(
            children: [
              Container(
                width: 44,
                height: 44,
                decoration: BoxDecoration(
                  color: PlanetTheme.surface,
                  borderRadius: BorderRadius.circular(12),
                ),
                child: Icon(icon, color: PlanetTheme.accent),
              ),
              const SizedBox(width: 12),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Text(
                      device.name,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(fontWeight: FontWeight.w600),
                    ),
                    const SizedBox(height: 3),
                    Text(
                      // Addresses are plumbing, not something the user should
                      // read: a linked device is described by its state.
                      'Account',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        fontSize: 12,
                        color: Colors.white54,
                      ),
                    ),
                    if (hostNeedsUpdate(device.hostVersion)) ...[
                      const SizedBox(height: 3),
                      const Text(
                        'Update PlanetDesk on this PC',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 11,
                          color: Color(0xFFFFB74D),
                        ),
                      ),
                    ],
                  ],
                ),
              ),
              const SizedBox(width: 6),
              _StatusPill(online: device.online),
              if (device.canWake)
                IconButton(
                  tooltip: 'Wake',
                  onPressed: () => wakeDevice(context, device),
                  icon: const Icon(Icons.power_settings_new, size: 28),
                  color: PlanetTheme.accent,
                )
              else
                IconButton(
                  tooltip: 'Connect',
                  onPressed: device.online
                      ? () {
                          debugPrint('PD connect tap ${device.address}');
                          Navigator.of(context).push(
                            MaterialPageRoute<void>(
                              builder: (_) => SessionPage(device: device),
                            ),
                          );
                        }
                      : null,
                  icon: const Icon(Icons.play_circle_fill, size: 30),
                  color: PlanetTheme.accent,
                ),
              PopupMenuButton<String>(
                tooltip: 'More',
                padding: EdgeInsets.zero,
                onSelected: (value) {
                  if (value == 'remove') onRemove();
                  if (value == 'rename') onRename();
                },
                itemBuilder: (_) => [
                  if (device.relayId != null)
                    const PopupMenuItem(value: 'rename', child: Text('Rename')),
                  const PopupMenuItem(value: 'remove', child: Text('Remove')),
                ],
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _StatusPill extends StatelessWidget {
  const _StatusPill({required this.online});
  final bool online;

  @override
  Widget build(BuildContext context) {
    final color = online ? const Color(0xFF4CD964) : Colors.grey;
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
      decoration: BoxDecoration(
        color: color.withValues(alpha: 0.16),
        borderRadius: BorderRadius.circular(999),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Container(
            width: 6,
            height: 6,
            decoration: BoxDecoration(shape: BoxShape.circle, color: color),
          ),
          const SizedBox(width: 5),
          Text(
            online ? 'Ready' : 'Offline',
            style: TextStyle(fontSize: 11, color: color),
          ),
        ],
      ),
    );
  }
}
