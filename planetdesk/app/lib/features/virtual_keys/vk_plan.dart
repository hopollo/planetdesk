import 'dart:convert';

/// Virtual key plan format. Plain JSON so
/// existing community layouts can be imported and exported unchanged.
class VkPlan {
  VkPlan({required this.name, required this.keys});

  final String name;
  final List<VkKey> keys;

  Map<String, dynamic> toJson() => {
    'config_info': {'name': name, 'source': ''},
    'virtual_keys': keys.map((k) => k.toJson()).toList(),
  };

  static VkPlan fromJson(Map<String, dynamic> json) {
    final info = json['config_info'] as Map<String, dynamic>? ?? const {};
    final keys = (json['virtual_keys'] as List<dynamic>? ?? const [])
        .cast<Map<String, dynamic>>()
        .map(VkKey.fromJson)
        .toList();
    return VkPlan(name: info['name'] as String? ?? 'Imported', keys: keys);
  }

  static VkPlan decode(String source) =>
      VkPlan.fromJson(jsonDecode(source) as Map<String, dynamic>);
}

enum VkType {
  singleKey('single_key'),
  swipeHold('direction_swipehold'),
  wheel('wheel'),
  mouse('mouse'),
  macro('macro');

  const VkType(this.wire);
  final String wire;

  static VkType parse(String v) => VkType.values.firstWhere(
    (t) => t.wire == v,
    orElse: () => VkType.singleKey,
  );
}

class VkKey {
  const VkKey({
    required this.type,
    required this.label,
    required this.displayName,
    required this.relX,
    required this.relY,
    this.radius = 56,
    this.pressAndLock = false,
  });

  final VkType type;
  final String label;
  final String displayName;

  /// Position as a percentage of the remote surface (0..100), origin top-left.
  final double relX;
  final double relY;
  final double radius;
  final bool pressAndLock;

  Map<String, dynamic> toJson() => {
    'type': type.wire,
    'label': label,
    'description': '',
    'display_name': displayName,
    'icon': {
      'position': {'rel_x': relX, 'rel_y': relY, 'layout': 'global'},
      'visibility': true,
      'radius': radius,
    },
    if (pressAndLock)
      'extra': {'press_can_be_dragged': true, 'press_and_lock': true},
  };

  static VkKey fromJson(Map<String, dynamic> json) {
    final icon = json['icon'] as Map<String, dynamic>? ?? const {};
    final pos = icon['position'] as Map<String, dynamic>? ?? const {};
    final extra = json['extra'] as Map<String, dynamic>? ?? const {};
    return VkKey(
      type: VkType.parse(json['type'] as String? ?? 'single_key'),
      label: json['label'] as String? ?? '',
      displayName:
          json['display_name'] as String? ?? json['label'] as String? ?? '',
      relX: (pos['rel_x'] as num?)?.toDouble() ?? 50,
      relY: (pos['rel_y'] as num?)?.toDouble() ?? 50,
      radius: (icon['radius'] as num?)?.toDouble() ?? 56,
      pressAndLock: extra['press_and_lock'] as bool? ?? false,
    );
  }
}

/// Default gaming layout: WASD movement pad plus mouse buttons.
VkPlan defaultPlan() => VkPlan(
  name: 'Default',
  keys: [
    const VkKey(
      type: VkType.swipeHold,
      label: 'W+A+S+D',
      displayName: 'wasd',
      relX: 20.4,
      relY: 72.3,
      radius: 70,
    ),
    const VkKey(
      type: VkType.mouse,
      label: 'MOUSE_PRIMARY',
      displayName: 'LMB',
      relX: 77.6,
      relY: 62.0,
    ),
    const VkKey(
      type: VkType.singleKey,
      label: 'SPACE',
      displayName: 'jump',
      relX: 50.0,
      relY: 88.0,
      radius: 64,
    ),
    const VkKey(
      type: VkType.singleKey,
      label: 'SHIFT',
      displayName: 'sprint',
      relX: 32.0,
      relY: 88.0,
      radius: 48,
      pressAndLock: true,
    ),
  ],
);
