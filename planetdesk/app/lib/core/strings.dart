import 'package:flutter/widgets.dart';

/// Copy for the desktop shell (device list and session chrome).
///
/// The app has no generated localisation pipeline yet, so these strings follow
/// the platform locale: French when it starts with `fr`, English otherwise.
/// Android keeps its existing copy, which is why this class only covers the
/// PC-to-PC desktop UI.
class PdStrings {
  const PdStrings(this.isFrench);

  final bool isFrench;

  static PdStrings of(BuildContext context) {
    final locale =
        Localizations.maybeLocaleOf(context) ??
        WidgetsBinding.instance.platformDispatcher.locale;
    return PdStrings(locale.languageCode.toLowerCase() == 'fr');
  }

  String _t(String en, String fr) => isFrench ? fr : en;

  // Device list shell
  String get remoteAccess => _t('Remote access', 'Accès à distance');
  String get thisAccountDevices =>
      _t("This account's devices", 'Appareils de ce compte');
  String get allDevices => _t('All devices', 'Tous les appareils');
  String get remoteAssistance =>
      _t('Remote assistance', 'Assistance à distance');
  String get startSession => _t('Start a session', 'Démarrer une session');
  String get favourites => _t('Favourites', 'Favoris');
  String get comingSoon => _t('Coming soon', 'Bientôt disponible');
  String get accessDesktop => _t('Access desktop', 'Accéder au bureau');
  String get fileTransfer => _t('File transfer', 'Transfert de fichiers');
  String get terminal => _t('Terminal', 'Terminal');
  String get account => _t('Account', 'Compte');
  String get signedOut => _t('Not signed in', 'Non connecté');
  String get noHostsYet => _t('No hosts yet', 'Aucun hôte pour le moment');
  String get noHostsBody => _t(
    'Sign in on the PC with the same account to see it here.',
    'Connectez-vous sur le PC avec le même compte pour le voir ici.',
  );
  String get noAccountDevices => _t(
    'No devices linked to this account yet. Sign in on the PC with the same account.',
    'Aucun appareil lié à ce compte. Connectez-vous sur le PC avec le même compte.',
  );
  String get assistanceTitle =>
      _t('Remote assistance', 'Assistance à distance');
  String get assistanceBody => _t(
    'Enter the device ID and the one-time code shown on the other PC. The '
        'code expires after a few minutes and works once.',
    'Saisissez l’identifiant de l’appareil et le code à usage unique affichés '
        'sur l’autre PC. Le code expire après quelques minutes et ne sert qu’une fois.',
  );
  String get assistanceDeviceId => _t('Device ID', 'Identifiant de l’appareil');
  String get assistanceCode => _t('One-time code', 'Code à usage unique');
  String get assistanceStart => _t(
    'Start assisted session',
    'Démarrer la session assistée',
  );
  String get assistanceNeedsBoth => _t(
    'Enter the full 9-digit ID and 6-digit code.',
    'Saisissez l’identifiant à 9 chiffres et le code à 6 chiffres.',
  );
  String get refresh => _t('Refresh', 'Actualiser');
  String get online => _t('Online', 'En ligne');
  String get ready => _t('Ready', 'Prêt');
  String get offline => _t('Offline', 'Hors ligne');
  String get linkedToAccount =>
      _t('linked to your account', 'lié à votre compte');
  String onlineCount(int count) => '${_t('Online', 'En ligne')} $count';

  // Session chrome
  String get controlCenter => _t('Control center', 'Centre de contrôle');
  String get quality => _t('Quality', 'Qualité');
  String get screen => _t('Screen', 'Écran');
  String get window => _t('Window', 'Fenêtre');
  String get windows => _t('Windows', 'Fenêtres');
  String get wholeScreen => _t('Whole screen', 'Tout l’écran');
  String get minimized => _t('minimized', 'réduite');

  /// Notice for a `window_status` from the host, null when nothing is wrong.
  String? windowStatus(String status) => switch (status) {
    'closed' => _t(
      'The window was closed. Showing the whole screen.',
      'La fenêtre a été fermée. Affichage de tout l’écran.',
    ),
    'failed' => _t(
      'This window cannot be shown. Showing the whole screen.',
      'Impossible d’afficher cette fenêtre. Affichage de tout l’écran.',
    ),
    'minimized' => _t(
      'Paused: the window is minimized on the PC.',
      'En pause : la fenêtre est réduite sur le PC.',
    ),
    'secure' => _t(
      'The PC shows a secure screen. The window will come back.',
      'Le PC affiche un écran sécurisé. La fenêtre reviendra.',
    ),
    _ => null,
  };
  String get privacy => _t('Privacy', 'Confidentialité');
  String get sound => _t('Sound', 'Son');
  String get tools => _t('Tools', 'Outils');
  String get statsOverlay =>
      _t('Stats overlay', 'Statistiques en surimpression');
  String get back => _t('Back', 'Retour');
  String get fullscreen => _t('Fullscreen', 'Plein écran');
  String get exitFullscreen => _t('Exit fullscreen', 'Quitter le plein écran');
  String get privacyScreen => _t('Privacy screen', 'Écran de confidentialité');
  String get privacyScreenBody => _t(
    'Blanks the host monitor, the stream keeps running',
    'Masque l’écran de l’hôte, le flux continue',
  );
  String get blockRemoteInput =>
      _t('Block remote input', 'Bloquer les entrées distantes');
  String get notSupportedByHost =>
      _t('Not supported by this host', 'Non pris en charge par cet hôte');
  String get viewOnly => _t('View only', 'Lecture seule');
  String get requestControl =>
      _t('Request control', 'Demander le contrôle');
  String get controlRequested =>
      _t('Request sent', 'Demande envoyée');
  String controlWants(String name) => name.trim().isEmpty
      ? _t('A viewer wants control', 'Un spectateur demande le contrôle')
      : _t('$name wants control', '$name demande le contrôle');
  String get accept => _t('Accept', 'Accepter');
  String get decline => _t('Decline', 'Refuser');
  String get audio => _t('Audio', 'Audio');
  String get soundBody =>
      _t('Stream the PC system audio', 'Diffuser le son du PC');
  String get files => _t('Files', 'Fichiers');
  String get filesFromPc => _t('Files from PC', 'Fichiers du PC');
  String get filesToPc => _t('Send files to PC', 'Envoyer des fichiers au PC');
  String get clipboard => _t('Clipboard', 'Presse-papiers');
  String get shortcuts => _t('Windows shortcuts', 'Raccourcis Windows');
  String get powerTimer => _t('Power timer', 'Minuteur d’alimentation');
  String get showDesktop => _t('Show desktop', 'Afficher le bureau');
  String get taskView => _t('Task view', 'Vue des tâches');
  String get endSession => _t('End session', 'Terminer la session');
  String get ctrlAltDel => _t('Ctrl+Alt+Del', 'Ctrl+Alt+Suppr');
  String get displaySettings =>
      _t('Display settings…', 'Paramètres d’affichage…');
  String get imageQuality => _t('Image quality', 'Qualité d’image');
  String get frameRate => _t('Frame rate', 'Fréquence d’images');
  String get codec => _t('Codec', 'Codec');
  String monitorTab(int index) =>
      _t('Screen ${index + 1}', 'Écran ${index + 1}');
  String get noMonitor => _t('Screen 1', 'Écran 1');
  String get addMonitor => _t('Add a screen', 'Ajouter un écran');
  String get virtualMonitorOn =>
      _t('Virtual screen on', 'Écran virtuel activé');
  String get connected => _t('Connected', 'Connecté');
  String get connecting => _t('Connecting…', 'Connexion…');
  String get transport => _t('Transport', 'Transport');
  String get latency => _t('Latency', 'Latence');
  String get dropped => _t('Dropped', 'Perdues');
  String get remoteRelay => _t('Cloud relay', 'Relais cloud');
  String fps(int value) => isFrench ? '$value i/s' : '$value FPS';
  String kbps(int value) => isFrench ? '$value kb/s' : '$value kbps';
  String ms(num value) =>
      '${value is double ? value.toStringAsFixed(0) : value} ms';
}
