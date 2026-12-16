import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../../core/account.dart';
import '../../core/models.dart';
import '../../core/strings.dart';
import '../../core/theme.dart';
import 'wake.dart';

/// Desktop home shell: a left sidebar with
/// "Remote access" and "Remote assistance" sections, and device cards with
/// quick actions on the right.
///
/// Android keeps [DevicesPage]'s mobile layout; this widget is only built on
/// Windows, macOS and Linux.
class DesktopDevicesView extends StatefulWidget {
  const DesktopDevicesView({
    super.key,
    required this.devices,
    required this.scanning,
    required this.onRefresh,
    required this.onAccount,
    required this.onOpen,
    required this.onAssist,
    required this.onRemove,
  });

  final List<Device> devices;
  final bool scanning;
  final VoidCallback onRefresh;
  final VoidCallback onAccount;
  final void Function(Device device, SessionTool tool) onOpen;

  /// Starts an assisted session from a host device ID + one-time code.
  final void Function(String deviceId, String code) onAssist;
  final ValueChanged<Device> onRemove;

  @override
  State<DesktopDevicesView> createState() => _DesktopDevicesViewState();
}

enum _Section { accountDevices, allDevices, assistance }

class _DesktopDevicesViewState extends State<DesktopDevicesView> {
  _Section _section = _Section.allDevices;

  List<Device> get _accountDevices =>
      widget.devices.where((d) => d.tags.contains('cloud')).toList();

  List<Device> get _shown => switch (_section) {
    _Section.accountDevices => _accountDevices,
    _Section.allDevices => widget.devices,
    _Section.assistance => const [],
  };

  @override
  Widget build(BuildContext context) {
    final s = PdStrings.of(context);
    return Scaffold(
      body: Row(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          _Sidebar(
            devices: widget.devices,
            accountCount: _accountDevices.length,
            section: _section,
            onSection: (section) => setState(() => _section = section),
            onAccount: widget.onAccount,
            onComingSoon: () => _comingSoon(context, s),
          ),
          const VerticalDivider(width: 1, thickness: 1, color: Colors.white12),
          Expanded(
            child: Column(
              children: [
                _Header(
                  title: switch (_section) {
                    _Section.accountDevices => s.thisAccountDevices,
                    _Section.allDevices => s.allDevices,
                    _Section.assistance => s.assistanceTitle,
                  },
                  subtitle: _section == _Section.assistance
                      ? null
                      : s.onlineCount(_shown.where((d) => d.online).length),
                  scanning: widget.scanning,
                  onRefresh: widget.onRefresh,
                ),
                const Divider(height: 1, thickness: 1, color: Colors.white12),
                Expanded(
                  child: switch (_section) {
                    _Section.assistance => _AssistancePanel(
                      title: s.assistanceTitle,
                      body: s.assistanceBody,
                      deviceIdLabel: s.assistanceDeviceId,
                      codeLabel: s.assistanceCode,
                      startLabel: s.assistanceStart,
                      needsBoth: s.assistanceNeedsBoth,
                      onStart: widget.onAssist,
                    ),
                    _ => _DeviceList(
                      devices: _shown,
                      emptyTitle: s.noHostsYet,
                      emptyBody: _section == _Section.accountDevices
                          ? s.noAccountDevices
                          : s.noHostsBody,
                      onOpen: widget.onOpen,
                      onRemove: widget.onRemove,
                    ),
                  },
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }

  void _comingSoon(BuildContext context, PdStrings s) {
    ScaffoldMessenger.maybeOf(context)?.showSnackBar(
      SnackBar(
        content: Text(s.comingSoon),
        duration: const Duration(seconds: 2),
      ),
    );
  }
}

class _Sidebar extends StatelessWidget {
  const _Sidebar({
    required this.devices,
    required this.accountCount,
    required this.section,
    required this.onSection,
    required this.onAccount,
    required this.onComingSoon,
  });

  final List<Device> devices;
  final int accountCount;
  final _Section section;
  final ValueChanged<_Section> onSection;
  final VoidCallback onAccount;
  final VoidCallback onComingSoon;

  @override
  Widget build(BuildContext context) {
    final s = PdStrings.of(context);
    return Container(
      width: 264,
      color: PlanetTheme.surface,
      child: SafeArea(
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Padding(
              padding: const EdgeInsets.fromLTRB(18, 18, 18, 14),
              child: Row(
                children: [
                  ClipRRect(
                    borderRadius: BorderRadius.circular(8),
                    child: Image.asset(
                      'assets/logo.png',
                      width: 30,
                      height: 30,
                      filterQuality: FilterQuality.medium,
                    ),
                  ),
                  const SizedBox(width: 10),
                  const Text(
                    'PlanetDesk',
                    style: TextStyle(fontWeight: FontWeight.w700, fontSize: 16),
                  ),
                ],
              ),
            ),
            Padding(
              padding: const EdgeInsets.fromLTRB(20, 10, 20, 6),
              child: Text(
                s.remoteAccess.toUpperCase(),
                style: const TextStyle(
                  fontSize: 10,
                  letterSpacing: 0.8,
                  color: Colors.white38,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ),
            _SideItem(
              key: const Key('side-account-devices'),
              icon: Icons.person_outline,
              label: s.thisAccountDevices,
              count: accountCount,
              selected: section == _Section.accountDevices,
              onTap: () => onSection(_Section.accountDevices),
            ),
            _SideItem(
              key: const Key('side-all-devices'),
              icon: Icons.devices_other,
              label: s.allDevices,
              count: devices.length,
              selected: section == _Section.allDevices,
              onTap: () => onSection(_Section.allDevices),
            ),
            Padding(
              padding: const EdgeInsets.fromLTRB(20, 20, 20, 6),
              child: Text(
                s.remoteAssistance.toUpperCase(),
                style: const TextStyle(
                  fontSize: 10,
                  letterSpacing: 0.8,
                  color: Colors.white38,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ),
            _SideItem(
              icon: Icons.support_agent,
              label: s.startSession,
              badge: s.comingSoon,
              selected: section == _Section.assistance,
              onTap: () => onSection(_Section.assistance),
            ),
            _SideItem(
              icon: Icons.star_border,
              label: s.favourites,
              badge: s.comingSoon,
              onTap: onComingSoon,
            ),
            const Spacer(),
            const Divider(height: 1, color: Colors.white12),
            _AccountTile(onTap: onAccount, label: s.account),
          ],
        ),
      ),
    );
  }
}

class _SideItem extends StatelessWidget {
  const _SideItem({
    super.key,
    required this.icon,
    required this.label,
    required this.onTap,
    this.count,
    this.badge,
    this.selected = false,
  });

  final IconData icon;
  final String label;
  final VoidCallback onTap;
  final int? count;
  final String? badge;
  final bool selected;

  @override
  Widget build(BuildContext context) {
    final color = selected ? PlanetTheme.accent : Colors.white70;
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 2),
      child: Material(
        color: selected
            ? PlanetTheme.accent.withValues(alpha: 0.14)
            : Colors.transparent,
        borderRadius: BorderRadius.circular(10),
        child: InkWell(
          borderRadius: BorderRadius.circular(10),
          onTap: onTap,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 10),
            child: Row(
              children: [
                Icon(icon, size: 18, color: color),
                const SizedBox(width: 10),
                Expanded(
                  child: Text(
                    label,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(fontSize: 13, color: color),
                  ),
                ),
                if (count != null)
                  Text(
                    '$count',
                    style: const TextStyle(fontSize: 11, color: Colors.white38),
                  ),
                if (badge != null)
                  Container(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 6,
                      vertical: 2,
                    ),
                    decoration: BoxDecoration(
                      color: Colors.white12,
                      borderRadius: BorderRadius.circular(999),
                    ),
                    child: Text(
                      badge!,
                      style: const TextStyle(
                        fontSize: 9,
                        color: Colors.white54,
                      ),
                    ),
                  ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

class _AccountTile extends StatelessWidget {
  const _AccountTile({required this.onTap, required this.label});

  final VoidCallback onTap;
  final String label;

  @override
  Widget build(BuildContext context) {
    final account = Account.instance;
    return InkWell(
      onTap: onTap,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 18, vertical: 12),
        child: Row(
          children: [
            Icon(
              account.signedIn ? Icons.person : Icons.person_outline,
              size: 20,
              color: Colors.white70,
            ),
            const SizedBox(width: 10),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(label, style: const TextStyle(fontSize: 12)),
                  Text(
                    account.signedIn
                        ? account.label
                        : PdStrings.of(context).signedOut,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(fontSize: 10, color: Colors.white38),
                  ),
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _Header extends StatelessWidget {
  const _Header({
    required this.title,
    required this.subtitle,
    required this.scanning,
    required this.onRefresh,
  });

  final String title;
  final String? subtitle;
  final bool scanning;
  final VoidCallback onRefresh;

  @override
  Widget build(BuildContext context) {
    final s = PdStrings.of(context);
    return SizedBox(
      height: 64,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 24),
        child: Row(
          children: [
            Flexible(
              child: Text(
                title,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(
                  fontSize: 18,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ),
            if (subtitle != null) ...[
              const SizedBox(width: 12),
              Flexible(
                child: Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 8,
                    vertical: 2,
                  ),
                  decoration: BoxDecoration(
                    color: PlanetTheme.accent.withValues(alpha: 0.16),
                    borderRadius: BorderRadius.circular(999),
                  ),
                  child: Text(
                    subtitle!,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                      fontSize: 11,
                      color: PlanetTheme.accent,
                    ),
                  ),
                ),
              ),
            ],
            const SizedBox(width: 12),
            const Spacer(),
            IconButton(
              tooltip: s.refresh,
              onPressed: scanning ? null : onRefresh,
              icon: scanning
                  ? const SizedBox(
                      width: 18,
                      height: 18,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : const Icon(Icons.refresh),
            ),
          ],
        ),
      ),
    );
  }
}

class _DeviceList extends StatelessWidget {
  const _DeviceList({
    required this.devices,
    required this.emptyTitle,
    required this.emptyBody,
    required this.onOpen,
    required this.onRemove,
  });

  final List<Device> devices;
  final String emptyTitle;
  final String emptyBody;
  final void Function(Device device, SessionTool tool) onOpen;
  final ValueChanged<Device> onRemove;

  @override
  Widget build(BuildContext context) {
    if (devices.isEmpty) {
      return Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 460),
          child: Container(
            padding: const EdgeInsets.symmetric(vertical: 40, horizontal: 28),
            decoration: BoxDecoration(
              color: PlanetTheme.surfaceHigh,
              borderRadius: BorderRadius.circular(16),
            ),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                const Icon(
                  Icons.devices_other,
                  size: 42,
                  color: Colors.white38,
                ),
                const SizedBox(height: 14),
                Text(
                  emptyTitle,
                  style: const TextStyle(fontWeight: FontWeight.w600),
                ),
                const SizedBox(height: 6),
                Text(
                  emptyBody,
                  textAlign: TextAlign.center,
                  style: const TextStyle(fontSize: 12, color: Colors.white54),
                ),
              ],
            ),
          ),
        ),
      );
    }
    return Center(
      child: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 980),
        child: ListView.separated(
          padding: const EdgeInsets.all(24),
          itemCount: devices.length,
          separatorBuilder: (_, _) => const SizedBox(height: 12),
          itemBuilder: (context, index) {
            final device = devices[index];
            return _DesktopDeviceCard(
              device: device,
              onOpen: onOpen,
              onRemove: onRemove,
            );
          },
        ),
      ),
    );
  }
}

class _DesktopDeviceCard extends StatelessWidget {
  const _DesktopDeviceCard({
    required this.device,
    required this.onOpen,
    required this.onRemove,
  });

  final Device device;
  final void Function(Device device, SessionTool tool) onOpen;
  final ValueChanged<Device> onRemove;

  @override
  Widget build(BuildContext context) {
    final s = PdStrings.of(context);
    final icon = switch (device.icon) {
      IconLike.desktop => Icons.desktop_windows,
      IconLike.laptop => Icons.laptop_mac,
      IconLike.phone => Icons.smartphone,
      IconLike.device => Icons.devices,
    };
    final detail = s.linkedToAccount;
    final info = Row(
      children: [
        Container(
          width: 52,
          height: 52,
          decoration: BoxDecoration(
            color: PlanetTheme.surface,
            borderRadius: BorderRadius.circular(14),
          ),
          child: Icon(icon, color: PlanetTheme.accent, size: 26),
        ),
        const SizedBox(width: 14),
        Expanded(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            mainAxisSize: MainAxisSize.min,
            children: [
              Row(
                children: [
                  Flexible(
                    child: Text(
                      device.name,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        fontWeight: FontWeight.w600,
                        fontSize: 15,
                      ),
                    ),
                  ),
                  const SizedBox(width: 10),
                  _StatusPill(online: device.online),
                ],
              ),
              const SizedBox(height: 4),
              Text(
                detail,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(fontSize: 12, color: Colors.white54),
              ),
              if (hostNeedsUpdate(device.hostVersion)) ...[
                const SizedBox(height: 3),
                const Text(
                  'Update PlanetDesk on this PC',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(fontSize: 11, color: Color(0xFFFFB74D)),
                ),
              ],
            ],
          ),
        ),
      ],
    );
    final actions = Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        if (device.canWake) ...[
          OutlinedButton.icon(
            onPressed: () => wakeDevice(context, device),
            icon: const Icon(Icons.power_settings_new, size: 18),
            label: const Text('Wake'),
          ),
          const SizedBox(width: 6),
        ],
        Tooltip(
          message: 'Connect',
          child: FilledButton.icon(
            onPressed: device.online
                ? () => onOpen(device, SessionTool.none)
                : null,
            icon: const Icon(Icons.play_circle_fill, size: 18),
            label: Text(s.accessDesktop),
          ),
        ),
        const SizedBox(width: 6),
        IconButton(
          tooltip: s.fileTransfer,
          onPressed: device.online
              ? () => onOpen(device, SessionTool.files)
              : null,
          icon: const Icon(Icons.swap_vert),
        ),
        IconButton(
          tooltip: s.terminal,
          onPressed: device.online
              ? () => onOpen(device, SessionTool.terminal)
              : null,
          icon: const Icon(Icons.terminal),
        ),
        PopupMenuButton<String>(
          tooltip: 'More',
          onSelected: (value) {
            if (value == 'remove') onRemove(device);
          },
          itemBuilder: (_) => [
            const PopupMenuItem(value: 'remove', child: Text('Remove')),
          ],
        ),
      ],
    );
    return Card(
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 18, vertical: 14),
        child: LayoutBuilder(
          builder: (context, constraints) {
            // Narrow windows put the quick actions under the host name instead
            // of squeezing them onto one line.
            if (constraints.maxWidth < 640) {
              return Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  info,
                  const SizedBox(height: 10),
                  Align(alignment: Alignment.centerRight, child: actions),
                ],
              );
            }
            return Row(
              children: [
                Expanded(child: info),
                const SizedBox(width: 16),
                actions,
              ],
            );
          },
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
    final s = PdStrings.of(context);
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
            online ? s.ready : s.offline,
            style: TextStyle(fontSize: 11, color: color),
          ),
        ],
      ),
    );
  }
}

class _AssistancePanel extends StatefulWidget {
  const _AssistancePanel({
    required this.title,
    required this.body,
    required this.deviceIdLabel,
    required this.codeLabel,
    required this.startLabel,
    required this.needsBoth,
    required this.onStart,
  });

  final String title;
  final String body;
  final String deviceIdLabel;
  final String codeLabel;
  final String startLabel;
  final String needsBoth;
  final void Function(String deviceId, String code) onStart;

  @override
  State<_AssistancePanel> createState() => _AssistancePanelState();
}

class _AssistancePanelState extends State<_AssistancePanel> {
  final _deviceId = TextEditingController();
  final _code = TextEditingController();
  String? _error;

  @override
  void dispose() {
    _deviceId.dispose();
    _code.dispose();
    super.dispose();
  }

  void _start() {
    // The host advertises the ID grouped as "123 456 789" and shows the code
    // the same way, so spaces and dashes are expected input, not an error.
    final id = _deviceId.text.replaceAll(RegExp(r'\D'), '');
    final code = _code.text.replaceAll(RegExp(r'\D'), '');
    if (id.length != 9 || code.length != 6) {
      setState(() => _error = widget.needsBoth);
      return;
    }
    setState(() => _error = null);
    widget.onStart(id, code);
  }

  @override
  Widget build(BuildContext context) {
    return SingleChildScrollView(
      padding: const EdgeInsets.symmetric(vertical: 32, horizontal: 24),
      child: Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 480),
          child: Container(
            padding: const EdgeInsets.symmetric(vertical: 32, horizontal: 28),
            decoration: BoxDecoration(
              color: PlanetTheme.surfaceHigh,
              borderRadius: BorderRadius.circular(16),
            ),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                const Icon(
                  Icons.support_agent,
                  size: 46,
                  color: PlanetTheme.accent,
                ),
                const SizedBox(height: 14),
                Text(
                  widget.title,
                  textAlign: TextAlign.center,
                  style: const TextStyle(
                    fontSize: 17,
                    fontWeight: FontWeight.w600,
                  ),
                ),
                const SizedBox(height: 8),
                Text(
                  widget.body,
                  textAlign: TextAlign.center,
                  style: const TextStyle(fontSize: 12, color: Colors.white54),
                ),
                const SizedBox(height: 20),
                TextField(
                  controller: _deviceId,
                  keyboardType: TextInputType.number,
                  inputFormatters: [
                    FilteringTextInputFormatter.digitsOnly,
                    LengthLimitingTextInputFormatter(9),
                  ],
                  decoration: InputDecoration(
                    labelText: widget.deviceIdLabel,
                    border: const OutlineInputBorder(),
                    counterText: '',
                  ),
                  onSubmitted: (_) => _start(),
                ),
                const SizedBox(height: 12),
                TextField(
                  controller: _code,
                  keyboardType: TextInputType.number,
                  inputFormatters: [
                    FilteringTextInputFormatter.digitsOnly,
                    LengthLimitingTextInputFormatter(6),
                  ],
                  decoration: InputDecoration(
                    labelText: widget.codeLabel,
                    border: const OutlineInputBorder(),
                    counterText: '',
                  ),
                  onSubmitted: (_) => _start(),
                ),
                if (_error != null) ...[
                  const SizedBox(height: 10),
                  Text(
                    _error!,
                    style: const TextStyle(
                      fontSize: 12,
                      color: Colors.orangeAccent,
                    ),
                  ),
                ],
                const SizedBox(height: 20),
                FilledButton.icon(
                  onPressed: _start,
                  icon: const Icon(Icons.link, size: 18),
                  label: Text(widget.startLabel),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
