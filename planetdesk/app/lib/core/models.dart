/// Host device as shown on the device list.
class Device {
  const Device({
    required this.id,
    required this.name,
    required this.os,
    required this.online,
    this.relayId,
    this.address = '127.0.0.1:47820',
    this.lanCertHash,
    this.lastSeen,
    this.tags = const [],
  });

  final String id;
  /// Stable id the relay routes to. Present for hosts published by a
  /// signed-in PC.
  final String? relayId;
  final String name;
  final String os;
  final bool online;

  /// `host:port` used by the Rust controller.
  final String address;

  /// SHA-256 of the host's LAN certificate, as the relay published it. The
  /// controller pins it before dialling [address]; without one the session
  /// takes the relay path instead of trusting any certificate.
  final String? lanCertHash;

  final String? lastSeen;
  final List<String> tags;

  Map<String, dynamic> toJson() => {
        'id': id,
        if (relayId != null) 'relayId': relayId,
        'name': name,
        'os': os,
        'online': online,
        'address': address,
        if (lanCertHash != null) 'lanCertHash': lanCertHash,
        if (lastSeen != null) 'lastSeen': lastSeen,
        'tags': tags,
      };

  factory Device.fromJson(Map<String, dynamic> json) => Device(
        id: json['id'] as String,
        relayId: json['relayId'] as String?,
        name: json['name'] as String? ?? 'Device',
        os: json['os'] as String? ?? 'windows',
        online: json['online'] as bool? ?? false,
        address: json['address'] as String? ?? '127.0.0.1:47820',
        lanCertHash: json['lanCertHash'] as String?,
        lastSeen: json['lastSeen'] as String?,
        tags: (json['tags'] as List?)?.cast<String>() ?? const [],
      );

  IconLike get icon => switch (os) {
        'windows' => IconLike.desktop,
        'macos' => IconLike.laptop,
        'android' => IconLike.phone,
        _ => IconLike.device,
      };
}

enum IconLike { desktop, laptop, phone, device }

/// A sheet or screen to open as soon as a session is connected. The desktop
/// device card uses this so "File transfer" and "Terminal" start the session
/// themselves instead of asking the user to click Access desktop first.
enum SessionTool { none, files, terminal }

/// Image quality tiers.
/// Framerate is a separate setting there, so it is separate here too.
enum QualityPreset {
  efficient('Efficient', 2500),
  performance('Performance 1080P', 8100),
  quality('Quality', 16000),
  ultra('Ultra', 25000);

  const QualityPreset(this.label, this.bitrateKbps);
  final String label;
  final int bitrateKbps;
}

/// Free-form bitrate range offered next to the presets, in kbps. The host
/// accepts any value; 1 Mbps keeps text readable and 100 Mbps covers 4K/high
/// motion without a preset. The slider moves in 0.1 Mbps steps, which can
/// express every preset exactly (including 8.1 Mbps).
const kMinBitrateKbps = 1000;
const kMaxBitrateKbps = 100000;
const kBitrateStepKbps = 100;

/// Snaps a slider position to the 0.1 Mbps grid and keeps it in range.
int snapBitrateKbps(double value) {
  final snapped = (value / kBitrateStepKbps).round() * kBitrateStepKbps;
  return snapped.clamp(kMinBitrateKbps, kMaxBitrateKbps);
}

/// Human label for a bitrate, e.g. `8.1 Mbps` or `100 Mbps`.
String bitrateLabel(int kbps) => kbps >= 10000
    ? '${(kbps / 1000).round()} Mbps'
    : '${(kbps / 1000).toStringAsFixed(1)} Mbps';

/// Framerate choices offered by the "Fréquence d'images" stepper.
const kFrameRates = <int>[30, 60, 90, 120, 144];

/// Encoder choices. The host falls back to H.264 when it has no HEVC MFT, so
/// picking HEVC is always safe; the next CaptureState reports what it used.
const kVideoCodecs = <String>['h264', 'hevc'];

String videoCodecLabel(String codec) =>
    codec == 'hevc' ? 'H.265 (HEVC)' : 'H.264';

/// Host system actions, values mirror `planetdesk.v1.SystemAction.Kind`.
enum SystemAction {
  lock(1),
  reboot(3),
  shutdown(4),
  sleep(5),
  mute(6),
  unmute(7),
  taskManager(8),
  showDesktop(9),
  showWindows(10);

  const SystemAction(this.code);
  final int code;
}

const demoDevices = <Device>[
  Device(
    id: 'pc-living-room',
    name: 'Living Room PC',
    os: 'windows',
    online: true,
    address: '127.0.0.1:47820',
    tags: ['RTX 4070', '1440p'],
  ),
  Device(
    id: 'macbook',
    name: 'MacBook Pro',
    os: 'macos',
    online: false,
    lastSeen: '2h ago',
  ),
  Device(
    id: 'pixel',
    name: 'Pixel 9',
    os: 'android',
    online: true,
  ),
];
