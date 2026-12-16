import 'dart:async';

import 'package:flutter/foundation.dart';

import 'account.dart';
import 'device_store.dart';
import 'models.dart';
import 'relay_devices.dart';

/// Mirrors this account's PCs from the relay into the local [DeviceStore].
///
/// The relay pushes the list on every change, so there is no presence polling
/// and no Firestore document per host: one authenticated socket per signed-in
/// app produces the same list on every phone. Rename and forget travel back
/// over that socket, so the next pushed list already carries the change.
class DeviceSync {
  DeviceSync._();

  static final DeviceSync instance = DeviceSync._();

  RelayDevices? _relay;
  String? _uid;
  Timer? _pollTimer;
  Timer? _tokenTimer;
  bool _attached = false;
  bool _starting = false;

  bool get isLive => _relay?.isOpen == true;

  /// Starts following [Account] changes once. Safe to call more than once.
  Future<void> attach() async {
    if (_attached) return;
    _attached = true;
    Account.instance.addListener(_onAccountChanged);
    await _onAccountChanged();
  }

  Future<void> _onAccountChanged() async {
    final account = Account.instance;
    if (!account.signedIn || !account.configured || kRelayAddress.isEmpty) {
      stop();
      return;
    }
    await start(account);
  }

  /// Opens the subscription for [account], or refreshes its token when it is
  /// already open. Idempotent: notifications can arrive in bursts.
  Future<void> start(Account account) async {
    if (!account.signedIn || !account.configured || kRelayAddress.isEmpty) {
      stop();
      return;
    }
    if (_starting) return;
    _starting = true;
    try {
      final uid = account.session?.uid ?? '';
      final token = await account.idToken();
      if (!account.signedIn) return;
      if (token == null || token.isEmpty || uid.isEmpty) return;
      final relay = _relay;
      if (relay != null && relay.isOpen && _uid == uid) {
        relay.setToken(token);
        _startTimers(account);
        return;
      }
      stop();
      final RelayDevices next;
      try {
        next = RelayDevices.create();
      } catch (e) {
        // A build without the Rust client keeps the local list only.
        debugPrint('relay device list unavailable: $e');
        return;
      }
      if (!next.start(relay: kRelayAddress, uid: uid, token: token)) {
        next.stop();
        return;
      }
      _relay = next;
      _uid = uid;
      _startTimers(account);
      next.refresh();
    } finally {
      _starting = false;
    }
  }

  void _startTimers(Account account) {
    _pollTimer ??= Timer.periodic(
      const Duration(seconds: 1),
      (_) => _drain(),
    );
    // A Firebase token lives an hour. Refreshing well before expiry means the
    // relay socket is re-authenticated in place instead of failing later.
    _tokenTimer ??= Timer.periodic(
      const Duration(seconds: 30),
      (_) => _refreshToken(account),
    );
  }

  Future<void> _refreshToken(Account account) async {
    if (!account.signedIn) {
      stop();
      return;
    }
    final token = await account.idToken();
    if (token == null || token.isEmpty) return;
    _relay?.setToken(token);
  }

  /// Asks the relay for the list again. Used by the manual refresh action.
  Future<void> refresh() async {
    final relay = _relay;
    if (relay != null && relay.isOpen) {
      relay.refresh();
      return;
    }
    await start(Account.instance);
  }

  /// Renames a PC of this account. The pushed list confirms it.
  bool rename(String id, String name) => _relay?.rename(id, name) ?? false;

  /// Drops a PC from the account registry.
  bool forget(String id) => _relay?.forget(id) ?? false;

  /// Asks the relay to wake a sleeping PC through another online PC of this
  /// account on the same subnet.
  bool wake(String id) => _relay?.wake(id) ?? false;

  void stop() {
    _pollTimer?.cancel();
    _pollTimer = null;
    _tokenTimer?.cancel();
    _tokenTimer = null;
    _relay?.stop();
    _relay = null;
    _uid = null;
  }

  /// Reads the newest pushed snapshot. Called once a second; the native side
  /// answers immediately when nothing changed.
  void _drain() {
    final snapshot = _relay?.poll();
    if (snapshot == null) return;
    final error = snapshot['error'];
    if (error is String && error.isNotEmpty) {
      debugPrint('relay device list: $error');
    }
    final list = snapshot['list'];
    if (list is List) _apply(list);
  }

  void _apply(List<dynamic> list) {
    final store = DeviceStore.instance;
    final seen = <String>{};
    // Reinstalling the host on a PC registers a new ID while the old entry
    // stays in the account registry. Keep one row per PC name: the online
    // entry wins, otherwise the first one the relay lists.
    final keep = <String, Map>{};
    for (final raw in list) {
      if (raw is! Map || raw['info'] is! Map) continue;
      final name =
          ((raw['info'] as Map)['name'] ?? '').toString().trim().toLowerCase();
      final key = name.isEmpty ? '#${(raw['info'] as Map)['id']}' : name;
      final current = keep[key];
      if (current == null ||
          (current['online'] != true && raw['online'] == true)) {
        keep[key] = raw;
      }
    }
    for (final raw in keep.values) {
      final info = raw['info'];
      if (info is! Map) continue;
      final id = (info['id'] ?? '').toString();
      if (id.isEmpty) continue;
      final address = (info['address'] ?? '').toString();
      final name = (info['name'] ?? '').toString().trim();
      // A host the user also added by hand is the same PC: update that row
      // instead of showing it twice.
      Device? existing;
      for (final device in store.devices) {
        if (device.relayId == id ||
            (address.isNotEmpty && device.address == address)) {
          existing = device;
          break;
        }
      }
      final Device device;
      try {
        device = Device(
          id: existing?.id ?? id,
          relayId: id,
          name: name.isEmpty ? (existing?.name ?? 'PC') : name,
          os: (info['os'] ?? existing?.os ?? 'windows').toString(),
          online: raw['online'] == true,
          address: address.isEmpty
              ? (existing?.address ?? '127.0.0.1:47820')
              : address,
          // Only the relay's value counts: a host that stopped publishing a
          // fingerprint (an older build, or a failed handshake) must lose the
          // old pin, so the session takes the relay instead of dialling with a
          // certificate that can no longer match.
          lanCertHash: _text(info['lan_cert_hash']),
          lastSeen: _text(raw['last_seen']),
          hostVersion: _text(info['version']),
          mac: _text(info['mac']),
          broadcast: _text(info['broadcast']),
          tags: const ['cloud'],
        );
      } catch (e) {
        debugPrint('relay device $id ignored: $e');
        continue;
      }
      seen.add(id);
      unawaited(store.upsert(device));
    }

    // The account is the only source of PCs: anything else on this phone
    // (old rows, PCs forgotten elsewhere, duplicates) goes.
    final kept = <String>{};
    for (final device in store.devices.toList()) {
      final id = device.relayId;
      if (id != null && seen.contains(id) && kept.add(id)) continue;
      unawaited(store.remove(device.id));
    }
  }

  static String? _text(Object? value) {
    if (value == null) return null;
    final text = value.toString().trim();
    return text.isEmpty ? null : text;
  }
}
