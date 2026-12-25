//! English and French text for the desktop window.
//!
//! Every string the user can see comes from this table. `Lang::system` follows
//! the Windows UI language and falls back to English; the Settings page lets the
//! user pick either language for the session.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    En,
    Fr,
}

impl Lang {
    pub fn from_code(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().as_str() {
            "en" => Some(Lang::En),
            "fr" => Some(Lang::Fr),
            _ => None,
        }
    }

    /// Windows' UI language, French when it is a French variant.
    #[cfg(windows)]
    pub fn system() -> Self {
        /// Primary language id for French, the low ten bits of a LANGID.
        const LANG_FRENCH: u16 = 0x0c;
        let langid = unsafe { GetUserDefaultUILanguage() };
        if langid & 0x03ff == LANG_FRENCH {
            Lang::Fr
        } else {
            Lang::En
        }
    }

    #[cfg(not(windows))]
    pub fn system() -> Self {
        match std::env::var("LANG") {
            Ok(value) if value.to_ascii_lowercase().starts_with("fr") => Lang::Fr,
            _ => Lang::En,
        }
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetUserDefaultUILanguage() -> u16;
}

/// One user-visible string. Keeping the keys typed means a typo is a compile
/// error instead of a blank label.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    AppName,
    Devices,
    Assistance,
    Settings,
    GetAndroidApp,
    NoLanDevices,
    GetAndroidAppHint,
    NotSignedIn,
    SignInGoogle,
    SignOut,
    SigningIn,
    Refresh,
    Online,
    Offline,
    ThisPc,
    AccessDesktop,
    Files,
    Terminal,
    SessionBack,
    SessionConnecting,
    SessionWaiting,
    SessionEnded,
    SessionError,
    SessionTaken,
    SessionTakenBody,
    UpdateRemoteTitle,
    UpdateRemoteBody,
    UpdateLocalTitle,
    UpdateLocalBody,
    UpdateNow,
    UpdateLater,
    Updating,
    UpdatingRemote,
    UpdatingLocal,
    UpdatedTitle,
    ControlledTitle,
    ControlledBy,
    UpdatedTo,
    UpdateTimeout,
    UpdateRetry,
    SessionQuality,
    SessionFullscreen,
    SessionFullscreenTip,
    SessionGameTip,
    SessionGameMode,
    SessionHotkeysOff,
    ViewOnly,
    RequestControl,
    ControlRequested,
    ControlRequestWants,
    ControlRequestAnonymous,
    Accept,
    Decline,
    DesktopTab,
    ControlTab,
    ClipboardTab,
    ControlHeading,
    ControlBody,
    Quality,
    FrameRate,
    Codec,
    Monitor,
    NoMonitors,
    Window,
    Fullscreen,
    ExitFullscreen,
    PrivacyScreen,
    PrivacyBody,
    Audio,
    AudioBody,
    ShowDesktop,
    TaskView,
    CtrlAltDel,
    Power,
    Lock,
    Restart,
    Shutdown,
    Sleep,
    Mute,
    Unmute,
    TaskManager,
    ConfirmAction,
    Cancel,
    StreamStats,
    HostFiles,
    Up,
    Download,
    Upload,
    DropFile,
    SelectDrive,
    LocalPane,
    RemotePane,
    UploadHint,
    DownloadHint,
    OpenRemoteFolder,
    QueuedFiles,
    NameColumn,
    SizeColumn,
    ChangedColumn,
    TransferWaiting,
    TransferDone,
    TransferFailed,
    ListingFailed,
    CommandPrompt,
    PowerShell,
    TerminalPlaceholder,
    TerminalClosed,
    TerminalError,
    TerminalHint,
    SendCtrlC,
    HostClipboard,
    ClipboardEmpty,
    SendToPc,
    CopyHere,
    ClipText,
    ClipFiles,
    ReadLocal,
    Copied,
    ClipboardSent,
    Close,
    AccountError,
    Language,
    LanguageEnglish,
    LanguageFrench,
    Appearance,
    DarkTheme,
    AssistanceHeading,
    AssistanceBody,
    AssistanceId,
    AssistanceCode,
    AssistanceSearching,
    AssistanceStart,
    AssistanceNeedsBoth,
    AssistanceNotFound,
    AssistanceRelayMissing,
    ThisDevice,
    RefreshStatus,
    ServiceRunning,
    ServiceUnreachable,
    ServiceHint,
    HostName,
    Save,
    RenameLocal,
    PcNameHint,
    HostAddress,
    HostVersion,
    HostAssist,
    HostAssistIdle,
    HostAssistCode,
    HostAssistStart,
    HostAssistStop,
    HostSettings,
    AllowRemoteControl,
    AllowFileTransfer,
    MultiViewer,
    AutoLock,
    AllowPower,
    PreventSleep,
    CloseToTray,
    AllowRemoteBoot,
    DownloadDir,
    Password,
    SetPassword,
    RemovePassword,
    StartWithWindows,
    SettingsHeading,
    SettingsBody,
    Version,
}

pub fn tr(lang: Lang, key: Key) -> &'static str {
    match lang {
        Lang::En => english(key),
        Lang::Fr => french(key),
    }
}

/// Substitutes the first `{}` in a translated template.
pub fn fill(template: &str, value: &str) -> String {
    template.replacen("{}", value, 1)
}

fn english(key: Key) -> &'static str {
    match key {
        Key::AppName => "PlanetDesk",
        Key::Devices => "Devices",
        Key::Assistance => "Assistance",
        Key::Settings => "Settings",
        Key::GetAndroidApp => "PLANETDESK ON ANDROID",
        Key::NoLanDevices => "No other PC on your account yet. Install PlanetDesk on it and sign in with the same Google account.",
        Key::GetAndroidAppHint => "Scan with your phone to get the app on Google Play.",
        Key::NotSignedIn => "Not signed in",
        Key::SignInGoogle => "Sign in with Google",
        Key::SignOut => "Sign out",
        Key::SigningIn => "Waiting for Google…",
        Key::Refresh => "Refresh",
        Key::Online => "Online",
        Key::Offline => "Offline",
        Key::ThisPc => "this PC",
        Key::AccessDesktop => "Access desktop",
        Key::Files => "Files",
        Key::Terminal => "Terminal",
        Key::SessionBack => "Devices",
        Key::SessionConnecting => "Connecting to {}…",
        Key::SessionWaiting => "Waiting for the first frame…",
        Key::SessionEnded => "Session ended",
        Key::SessionError => "Connection problem",
        Key::SessionFullscreenTip => "Press F11 to exit full screen",
        Key::SessionGameTip => "Press Ctrl+Alt+G to exit game mode",
        Key::SessionTaken => "Another device took control",
        Key::SessionTakenBody => {
            "This PC is now controlled from another device. Go back and connect again to take it back."
        }
        Key::UpdateRemoteTitle => "Update the remote PC?",
        Key::UpdateRemoteBody => {
            "The remote PC runs an older version of PlanetDesk. Update it now? It restarts on its own and this session reconnects automatically."
        }
        Key::UpdateLocalTitle => "Update this PC?",
        Key::UpdateLocalBody => {
            "The remote PC runs a newer PlanetDesk. Install it here now? PlanetDesk closes and reopens by itself."
        }
        Key::UpdateNow => "Update now",
        Key::UpdateLater => "Later",
        Key::Updating => "Updating…",
        Key::UpdatingRemote => "Updating the remote PC. Reconnecting automatically…",
        Key::UpdatedTitle => "PlanetDesk was updated",
        Key::ControlledTitle => "Remote control started",
        Key::ControlledBy => "{} is now controlling",
        Key::UpdatingLocal => "Installing the update on this PC. PlanetDesk will reopen…",
        Key::UpdatedTo => "Update complete",
        Key::UpdateTimeout => {
            "The other PC did not come back in time. Check that it is on, then retry."
        }
        Key::UpdateRetry => "Retry",
        Key::SessionQuality => "{} fps · {} ms",
        Key::SessionHotkeysOff => "Win and Alt+Tab stay on this PC: the hotkey hook is unavailable.",
        Key::ViewOnly => "View only",
        Key::RequestControl => "Request control",
        Key::ControlRequested => "Request sent",
        Key::ControlRequestWants => "{} wants control",
        Key::ControlRequestAnonymous => "A viewer wants control",
        Key::Accept => "Accept",
        Key::Decline => "Decline",
        Key::SessionFullscreen => "Full screen (F11)",
        Key::SessionGameMode => "Game mode (Ctrl+Alt+G)",
        Key::DesktopTab => "Desktop",
        Key::ControlTab => "Control center",
        Key::ClipboardTab => "Clipboard",
        Key::ControlHeading => "Remote control",
        Key::ControlBody => "Tune the stream, switch monitors and reach host actions.",
        Key::Quality => "Image quality",
        Key::FrameRate => "Frame rate",
        Key::Codec => "Codec",
        Key::Monitor => "Monitor",
        Key::NoMonitors => "The host has not listed a monitor yet.",
        Key::Window => "Window",
        Key::Fullscreen => "Fullscreen",
        Key::ExitFullscreen => "Exit fullscreen",
        Key::PrivacyScreen => "Privacy screen",
        Key::PrivacyBody => "Blanks the host monitor while the stream keeps running.",
        Key::Audio => "Host audio",
        Key::AudioBody => "Ask the host to stream system sound.",
        Key::ShowDesktop => "Show desktop",
        Key::TaskView => "Task view",
        Key::CtrlAltDel => "Ctrl+Alt+Del",
        Key::Power => "Power",
        Key::Lock => "Lock",
        Key::Restart => "Restart",
        Key::Shutdown => "Shut down",
        Key::Sleep => "Sleep",
        Key::Mute => "Mute",
        Key::Unmute => "Unmute",
        Key::TaskManager => "Task manager",
        Key::ConfirmAction => "Click the same button again to confirm.",
        Key::Cancel => "Cancel",
        Key::StreamStats => "Stream",
        Key::HostFiles => "remote PC",
        Key::Up => "Up",
        Key::Download => "Download",
        Key::Upload => "Upload",
        Key::DropFile => "Double-click a file to copy it to the other side, or drop files on this window.",
        Key::SelectDrive => "Pick a drive or type a host folder.",
        Key::LocalPane => "Local",
        Key::RemotePane => "Remote",
        Key::UploadHint => "Send the selected file to the folder open on the right",
        Key::DownloadHint => "Copy the selected file to the folder open on the left",
        Key::OpenRemoteFolder => "open a folder on the remote side first",
        Key::QueuedFiles => "{} file(s) waiting",
        Key::NameColumn => "Name",
        Key::SizeColumn => "Size",
        Key::ChangedColumn => "Changed",
        Key::TransferWaiting => "Waiting for the host…",
        Key::TransferDone => "Done",
        Key::TransferFailed => "Transfer failed: {}",
        Key::ListingFailed => "Cannot list: {}",
        Key::CommandPrompt => "Command Prompt",
        Key::PowerShell => "PowerShell",
        Key::TerminalPlaceholder => "Type a command and press Enter",
        Key::TerminalClosed => "Shell closed (exit {})",
        Key::TerminalError => "Shell error: {}",
        Key::TerminalHint => "Each tab is a real shell on the host. ANSI colours are stripped.",
        Key::SendCtrlC => "Ctrl+C",
        Key::HostClipboard => "Host clipboard",
        Key::ClipboardEmpty => "The host clipboard is empty.",
        Key::SendToPc => "Send to PC",
        Key::CopyHere => "Copy on this PC",
        Key::ClipText => "Text to send",
        Key::ClipFiles => "Files on the host clipboard",
        Key::ReadLocal => "Read this PC's clipboard",
        Key::Copied => "Copied.",
        Key::ClipboardSent => "Sent to the host.",
        Key::Close => "Close",
        Key::AccountError => "Account: {}",
        Key::Language => "Language",
        Key::LanguageEnglish => "English",
        Key::LanguageFrench => "Français",
        Key::Appearance => "APPEARANCE",
        Key::DarkTheme => "Dark theme",
        Key::AssistanceHeading => "Remote assistance",
        Key::AssistanceBody => {
            "Share this PC's ID and a one-time code with the person helping you. Code generation arrives with the assistance package."
        }
        Key::AssistanceId => "Device ID",
        Key::AssistanceCode => "One-time code",
        Key::AssistanceSearching => "Searching…",
        Key::AssistanceStart => "Start assistance",
        Key::AssistanceNeedsBoth => "Enter the PC ID and the six-digit code.",
        Key::AssistanceNotFound => "This PC is not on the local network.",
        Key::AssistanceRelayMissing => {
            "This PC is off the network and no relay is configured."
        }
        Key::ThisDevice => "This device",
        Key::RefreshStatus => "Refresh",
        Key::ServiceRunning => "Service running",
        Key::ServiceUnreachable => "Service not reachable",
        Key::ServiceHint => {
            "Install and start the PlanetDesk service to see and change this PC's settings."
        }
        Key::HostName => "PC name",
        Key::Save => "Save",
        Key::RenameLocal => "Rename on this PC only",
        Key::PcNameHint => "Shown to your other devices. Leave empty to use the Windows name.",
        Key::HostAddress => "Address",
        Key::HostVersion => "Version",
        Key::HostAssist => "Remote assistance",
        Key::HostAssistIdle => "No code is active.",
        Key::HostAssistCode => "Code {} · expires in {} s",
        Key::HostAssistStart => "Create a code",
        Key::HostAssistStop => "Stop assistance",
        Key::HostSettings => "Access settings",
        Key::AllowRemoteControl => "Allow remote control",
        Key::AllowFileTransfer => "Allow file transfer",
        Key::MultiViewer => "Allow additional view-only viewers",
        Key::AutoLock => "Lock this PC when a session ends",
        Key::AllowPower => "Allow shutdown and restart",
        Key::PreventSleep => "Keep this PC awake",
        Key::CloseToTray => "Closing the window keeps PlanetDesk in the tray",
        Key::AllowRemoteBoot => "Allow this PC to be woken remotely",
        Key::DownloadDir => "Received files folder",
        Key::Password => "Connection password",
        Key::SetPassword => "Set password",
        Key::RemovePassword => "Remove",
        Key::StartWithWindows => "Start PlanetDesk with Windows",
        Key::SettingsHeading => "Settings",
        Key::SettingsBody => "Language, appearance and account live here.",
        Key::Version => "Version {}",
    }
}

fn french(key: Key) -> &'static str {
    match key {
        Key::AppName => "PlanetDesk",
        Key::Devices => "Appareils",
        Key::Assistance => "Assistance",
        Key::Settings => "Paramètres",
        Key::GetAndroidApp => "PLANETDESK SUR ANDROID",
        Key::NoLanDevices => "Aucun autre PC sur votre compte. Installez PlanetDesk dessus et connectez-vous avec le même compte Google.",
        Key::GetAndroidAppHint => "Scannez avec votre téléphone pour obtenir l'app sur Google Play.",
        Key::NotSignedIn => "Non connecté",
        Key::SignInGoogle => "Se connecter avec Google",
        Key::SignOut => "Se déconnecter",
        Key::SigningIn => "En attente de Google…",
        Key::Refresh => "Actualiser",
        Key::Online => "En ligne",
        Key::Offline => "Hors ligne",
        Key::ThisPc => "cet ordinateur",
        Key::AccessDesktop => "Accéder au bureau",
        Key::Files => "Fichiers",
        Key::Terminal => "Terminal",
        Key::SessionBack => "Appareils",
        Key::SessionConnecting => "Connexion à {}…",
        Key::SessionWaiting => "En attente de la première image…",
        Key::SessionEnded => "Session terminée",
        Key::SessionError => "Problème de connexion",
        Key::SessionFullscreenTip => "Appuyez sur F11 pour quitter le plein écran",
        Key::SessionGameTip => "Appuyez sur Ctrl+Alt+G pour quitter le mode jeu",
        Key::SessionTaken => "Un autre appareil a pris le contrôle",
        Key::SessionTakenBody => {
            "Ce PC est maintenant contrôlé depuis un autre appareil. Revenez en arrière et reconnectez-vous pour le reprendre."
        }
        Key::UpdateRemoteTitle => "Mettre à jour le PC distant ?",
        Key::UpdateRemoteBody => {
            "Le PC distant utilise une ancienne version de PlanetDesk. Le mettre à jour maintenant ? Il redémarre seul et cette session se reconnecte automatiquement."
        }
        Key::UpdateLocalTitle => "Mettre à jour ce PC ?",
        Key::UpdateLocalBody => {
            "Le PC distant a une version plus récente de PlanetDesk. L'installer ici maintenant ? PlanetDesk se ferme et se rouvre tout seul."
        }
        Key::UpdateNow => "Mettre à jour",
        Key::UpdateLater => "Plus tard",
        Key::Updating => "Mise à jour…",
        Key::UpdatingRemote => {
            "Mise à jour du PC distant. Reconnexion automatique…"
        }
        Key::UpdatedTitle => "PlanetDesk a été mis à jour",
        Key::ControlledTitle => "Contrôle à distance démarré",
        Key::ControlledBy => "{} a pris le contrôle",
        Key::UpdatingLocal => {
            "Installation de la mise à jour sur ce PC. PlanetDesk va se rouvrir…"
        }
        Key::UpdatedTo => "Mise à jour terminée",
        Key::UpdateTimeout => {
            "L'autre PC n'est pas revenu à temps. Vérifiez qu'il est allumé, puis réessayez."
        }
        Key::UpdateRetry => "Réessayer",
        Key::SessionQuality => "{} i/s · {} ms",
        Key::SessionHotkeysOff => {
            "Win et Alt+Tab restent sur ce PC : le crochet clavier est indisponible."
        }
        Key::ViewOnly => "Lecture seule",
        Key::RequestControl => "Demander le contrôle",
        Key::ControlRequested => "Demande envoyée",
        Key::ControlRequestWants => "{} demande le contrôle",
        Key::ControlRequestAnonymous => "Un spectateur demande le contrôle",
        Key::Accept => "Accepter",
        Key::Decline => "Refuser",
        Key::SessionFullscreen => "Plein écran (F11)",
        Key::SessionGameMode => "Mode jeu (Ctrl+Alt+G)",
        Key::DesktopTab => "Bureau",
        Key::ControlTab => "Centre de contrôle",
        Key::ClipboardTab => "Presse-papiers",
        Key::ControlHeading => "Contrôle à distance",
        Key::ControlBody => "Réglez le flux, changez d'écran et lancez des actions sur le PC.",
        Key::Quality => "Qualité d'image",
        Key::FrameRate => "Fréquence d'images",
        Key::Codec => "Codec",
        Key::Monitor => "Écran",
        Key::NoMonitors => "Le PC n'a pas encore listé d'écran.",
        Key::Window => "Fenêtre",
        Key::Fullscreen => "Plein écran",
        Key::ExitFullscreen => "Quitter le plein écran",
        Key::PrivacyScreen => "Écran de confidentialité",
        Key::PrivacyBody => "Masque l'écran du PC pendant que le flux continue.",
        Key::Audio => "Son du PC",
        Key::AudioBody => "Demande au PC de diffuser le son du système.",
        Key::ShowDesktop => "Afficher le bureau",
        Key::TaskView => "Vue des tâches",
        Key::CtrlAltDel => "Ctrl+Alt+Suppr",
        Key::Power => "Alimentation",
        Key::Lock => "Verrouiller",
        Key::Restart => "Redémarrer",
        Key::Shutdown => "Éteindre",
        Key::Sleep => "Veille",
        Key::Mute => "Couper le son",
        Key::Unmute => "Rétablir le son",
        Key::TaskManager => "Gestionnaire des tâches",
        Key::ConfirmAction => "Cliquez encore sur le même bouton pour confirmer.",
        Key::Cancel => "Annuler",
        Key::StreamStats => "Flux",
        Key::HostFiles => "PC distant",
        Key::Up => "Remonter",
        Key::Download => "Télécharger",
        Key::Upload => "Envoyer",
        Key::DropFile => "Double-cliquez sur un fichier pour le copier de l'autre côté, ou déposez des fichiers sur cette fenêtre.",
        Key::SelectDrive => "Choisissez un disque ou saisissez un dossier.",
        Key::LocalPane => "Local",
        Key::RemotePane => "Distant",
        Key::UploadHint => "Envoyer le fichier sélectionné dans le dossier ouvert à droite",
        Key::DownloadHint => "Copier le fichier sélectionné dans le dossier ouvert à gauche",
        Key::OpenRemoteFolder => "ouvrez d'abord un dossier côté distant",
        Key::QueuedFiles => "{} fichier(s) en attente",
        Key::NameColumn => "Nom",
        Key::SizeColumn => "Taille",
        Key::ChangedColumn => "Modifié",
        Key::TransferWaiting => "En attente du PC…",
        Key::TransferDone => "Terminé",
        Key::TransferFailed => "Échec du transfert : {}",
        Key::ListingFailed => "Lecture impossible : {}",
        Key::CommandPrompt => "Invite de commandes",
        Key::PowerShell => "PowerShell",
        Key::TerminalPlaceholder => "Saisissez une commande puis Entrée",
        Key::TerminalClosed => "Terminal fermé (code {})",
        Key::TerminalError => "Erreur du terminal : {}",
        Key::TerminalHint => "Chaque onglet est un vrai terminal sur le PC. Les couleurs ANSI sont retirées.",
        Key::SendCtrlC => "Ctrl+C",
        Key::HostClipboard => "Presse-papiers du PC",
        Key::ClipboardEmpty => "Le presse-papiers du PC est vide.",
        Key::SendToPc => "Envoyer au PC",
        Key::CopyHere => "Copier sur ce PC",
        Key::ClipText => "Texte à envoyer",
        Key::ClipFiles => "Fichiers dans le presse-papiers du PC",
        Key::ReadLocal => "Lire le presse-papiers de ce PC",
        Key::Copied => "Copié.",
        Key::ClipboardSent => "Envoyé au PC.",
        Key::Close => "Fermer",
        Key::AccountError => "Compte : {}",
        Key::Language => "Langue",
        Key::LanguageEnglish => "English",
        Key::LanguageFrench => "Français",
        Key::Appearance => "APPARENCE",
        Key::DarkTheme => "Thème sombre",
        Key::AssistanceHeading => "Assistance à distance",
        Key::AssistanceBody => {
            "Partagez l'identifiant de ce PC et un code à usage unique avec la personne qui vous aide. La génération du code arrivera avec le lot assistance."
        }
        Key::AssistanceId => "Identifiant de l'appareil",
        Key::AssistanceCode => "Code à usage unique",
        Key::AssistanceSearching => "Recherche…",
        Key::AssistanceStart => "Démarrer l'assistance",
        Key::AssistanceNeedsBoth => "Saisissez l'identifiant du PC et le code à six chiffres.",
        Key::AssistanceNotFound => "Ce PC n'est pas sur le réseau local.",
        Key::AssistanceRelayMissing => {
            "Ce PC est hors du réseau et aucun relais n'est configuré."
        }
        Key::ThisDevice => "Cet appareil",
        Key::RefreshStatus => "Actualiser",
        Key::ServiceRunning => "Service actif",
        Key::ServiceUnreachable => "Service injoignable",
        Key::ServiceHint => {
            "Installez et démarrez le service PlanetDesk pour voir et modifier les réglages de ce PC."
        }
        Key::HostName => "Nom du PC",
        Key::Save => "Enregistrer",
        Key::RenameLocal => "Renommer sur ce PC uniquement",
        Key::PcNameHint => "Visible par vos autres appareils. Laissez vide pour le nom Windows.",
        Key::HostAddress => "Adresse",
        Key::HostVersion => "Version",
        Key::HostAssist => "Assistance à distance",
        Key::HostAssistIdle => "Aucun code actif.",
        Key::HostAssistCode => "Code {} · expire dans {} s",
        Key::HostAssistStart => "Créer un code",
        Key::HostAssistStop => "Arrêter l'assistance",
        Key::HostSettings => "Réglages d'accès",
        Key::AllowRemoteControl => "Autoriser le contrôle à distance",
        Key::AllowFileTransfer => "Autoriser le transfert de fichiers",
        Key::MultiViewer => "Autoriser des spectateurs en lecture seule",
        Key::AutoLock => "Verrouiller ce PC à la fin d'une session",
        Key::AllowPower => "Autoriser l'arrêt et le redémarrage",
        Key::PreventSleep => "Garder ce PC éveillé",
        Key::CloseToTray => "Fermer la fenêtre garde PlanetDesk dans la zone de notification",
        Key::AllowRemoteBoot => "Autoriser le réveil à distance",
        Key::DownloadDir => "Dossier des fichiers reçus",
        Key::Password => "Mot de passe de connexion",
        Key::SetPassword => "Définir",
        Key::RemovePassword => "Supprimer",
        Key::StartWithWindows => "Démarrer PlanetDesk avec Windows",
        Key::SettingsHeading => "Paramètres",
        Key::SettingsBody => "La langue, l'apparence et le compte se règlent ici.",
        Key::Version => "Version {}",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_string_exists_in_both_languages() {
        for key in [Key::Devices, Key::Assistance, Key::Settings, Key::Refresh] {
            assert!(!tr(Lang::En, key).is_empty());
            assert!(!tr(Lang::Fr, key).is_empty());
        }
        assert_ne!(tr(Lang::En, Key::Devices), tr(Lang::Fr, Key::Devices));
    }

    #[test]
    fn placeholder_is_filled_once() {
        assert_eq!(fill(tr(Lang::Fr, Key::Version), "0.1.0"), "Version 0.1.0");
    }

    #[test]
    fn language_codes_are_honoured() {
        assert_eq!(Lang::from_code("fr"), Some(Lang::Fr));
        assert_eq!(Lang::from_code("EN"), Some(Lang::En));
        assert_eq!(Lang::from_code("auto"), None);
    }
}
