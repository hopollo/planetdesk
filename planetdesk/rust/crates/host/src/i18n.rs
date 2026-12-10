//! English and French text for the host window.
//!
//! The window is hand-drawn GDI, so there is no platform localisation to hook
//! into: every string the user can see comes from this table. `language` in the
//! settings file picks a language; the default `auto` follows the Windows UI
//! language and falls back to English.

// The controller has its own translation table; this one now only serves the
// strings the host still emits itself.
#![allow(dead_code)]

use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    En,
    Fr,
}

impl Lang {
    /// Settings values this language understands.
    fn from_code(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().as_str() {
            "en" => Some(Lang::En),
            "fr" => Some(Lang::Fr),
            _ => None,
        }
    }
}

/// 0 means "not resolved yet", then `Lang as u8 + 1`.
static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Resolves the configured language once and stores it. The window calls this
/// at startup and after the user cycles the language row.
pub fn init() {
    set(configured_or_system());
}

fn set(lang: Lang) {
    CURRENT.store(lang as u8 + 1, Ordering::Relaxed);
}

/// Language in force, resolving `auto` on first use.
pub fn current() -> Lang {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Lang::En,
        2 => Lang::Fr,
        _ => {
            let lang = configured_or_system();
            set(lang);
            lang
        }
    }
}

fn configured_or_system() -> Lang {
    Lang::from_code(&crate::settings::language()).unwrap_or_else(system_lang)
}

/// Windows' UI language, French when it is a French variant.
#[cfg(windows)]
fn system_lang() -> Lang {
    /// Primary language id for French, the low ten bits of a LANGID.
    const LANG_FRENCH: u16 = 0x0c;
    let langid = unsafe { GetUserDefaultUILanguage() };
    if langid & 0x03ff == LANG_FRENCH {
        Lang::Fr
    } else {
        Lang::En
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetUserDefaultUILanguage() -> u16;
}

/// Other platforms have no window to translate in normal builds; honour LANG
/// anyway so tests and future ports behave sensibly.
#[cfg(not(windows))]
fn system_lang() -> Lang {
    match std::env::var("LANG") {
        Ok(value) if value.to_ascii_lowercase().starts_with("fr") => Lang::Fr,
        _ => Lang::En,
    }
}

/// One user-visible string. Keeping the keys typed means a typo is a compile
/// error instead of a blank label.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    AppName,
    StillRunningTitle,
    StillRunningBody,
    ChooseFolderTitle,
    TrayOpen,
    TrayDisableRemote,
    TrayEnableRemote,
    Quit,
    ThisPc,
    ThisPcNamed,
    MyDevices,
    MyDevicesCount,
    NoOtherPcs,
    Online,
    Offline,
    ThisPcSuffix,
    YourAccount,
    NotSignedIn,
    SignInHint,
    ADevice,
    InControl,
    StartWithWindows,
    General,
    PreventSleep,
    CloseToTray,
    AllowRemoteBoot,
    NotSetControllerChooses,
    ReceivedFilesFolder,
    Open,
    Security,
    AllowRemoteControl,
    AllowFileTransfer,
    LockOnDisconnect,
    AllowPowerControl,
    ConnectionPassword,
    PasswordHint,
    AssistSection,
    AssistDeviceId,
    AssistCode,
    AssistShow,
    AssistHide,
    AssistRemaining,
    AssistHidden,
    Change,
    Set,
    RecentConnections,
    NoConnections,
    SigningIn,
    SignInGoogle,
    SignOut,
    Language,
    LanguageAuto,
    LanguageEnglish,
    LanguageFrench,
    UnknownTime,
    JustNow,
    MinutesAgo,
    HoursAgo,
    DaysAgo,
    StartingUp,
    Listening,
    SessionStarting,
    SessionEnded,
    Streaming,
    LinkedAccount,
    ListedAccount,
    WaitingGoogle,
    SessionExpired,
    ReasonClosed,
}

/// The string in the language currently in force.
pub fn tr(key: Key) -> &'static str {
    tr_in(current(), key)
}

/// The string in a given language; tests use this without touching globals.
pub fn tr_in(lang: Lang, key: Key) -> &'static str {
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
        Key::StillRunningTitle => "PlanetDesk is still running",
        Key::StillRunningBody => {
            "It keeps serving sessions from the notification area. Click the icon to open it."
        }
        Key::ChooseFolderTitle => "Choose the folder for files sent from a controller",
        Key::TrayOpen => "Open PlanetDesk",
        Key::TrayDisableRemote => "Disable remote control",
        Key::TrayEnableRemote => "Enable remote control",
        Key::Quit => "Quit",
        Key::ThisPc => "This PC",
        Key::ThisPcNamed => "This PC · {}",
        Key::MyDevices => "MY DEVICES",
        Key::MyDevicesCount => "MY DEVICES · {}",
        Key::NoOtherPcs => "No other PCs on this account yet.",
        Key::Online => "Online",
        Key::Offline => "Offline",
        Key::ThisPcSuffix => "{} · this PC",
        Key::YourAccount => "YOUR ACCOUNT",
        Key::NotSignedIn => "Not signed in",
        Key::SignInHint => "Sign in so your phones and other PCs find this one on their own.",
        Key::ADevice => "A device",
        Key::InControl => "{} is in control",
        Key::StartWithWindows => "Start PlanetDesk with Windows",
        Key::General => "GENERAL",
        Key::PreventSleep => "Prevent sleep while running",
        Key::CloseToTray => "Closing the window keeps it in the tray",
        Key::AllowRemoteBoot => "Allow the phone to start this PC",
        Key::NotSetControllerChooses => "Not set - the controller chooses",
        Key::ReceivedFilesFolder => "Received files folder",
        Key::Open => "Open",
        Key::Security => "SECURITY",
        Key::AllowRemoteControl => "Allow remote control",
        Key::AllowFileTransfer => "Allow file transfer",
        Key::LockOnDisconnect => "Lock PC when controller disconnects",
        Key::AllowPowerControl => "Allow power control",
        Key::ConnectionPassword => "Connection password",
        Key::PasswordHint => "type, Enter saves, empty removes",
        Key::AssistSection => "REMOTE ASSISTANCE",
        Key::AssistDeviceId => "Device ID",
        Key::AssistCode => "One-time code",
        Key::AssistShow => "Show a code",
        Key::AssistHide => "Hide the code",
        Key::AssistRemaining => "{} min left",
        Key::AssistHidden => "hidden",
        Key::Change => "Change",
        Key::Set => "Set",
        Key::RecentConnections => "RECENT CONNECTIONS",
        Key::NoConnections => "No controller has connected yet.",
        Key::SigningIn => "Signing in…",
        Key::SignInGoogle => "Sign in with Google",
        Key::SignOut => "Sign out",
        Key::Language => "Language",
        Key::LanguageAuto => "Automatic",
        Key::LanguageEnglish => "English",
        Key::LanguageFrench => "Français",
        Key::UnknownTime => "unknown time",
        Key::JustNow => "just now",
        Key::MinutesAgo => "{}m ago",
        Key::HoursAgo => "{}h ago",
        Key::DaysAgo => "{}d ago",
        Key::StartingUp => "Starting up",
        Key::Listening => "Listening for controllers",
        Key::SessionStarting => "Session starting",
        Key::SessionEnded => "Session ended ({})",
        Key::Streaming => "Streaming",
        Key::LinkedAccount => "Linked to your account",
        Key::ListedAccount => "Listed in your account",
        Key::WaitingGoogle => "Waiting for Google…",
        Key::SessionExpired => "Session expired: {}",
        Key::ReasonClosed => "disconnected",
    }
}

fn french(key: Key) -> &'static str {
    match key {
        Key::AppName => "PlanetDesk",
        Key::StillRunningTitle => "PlanetDesk fonctionne toujours",
        Key::StillRunningBody => {
            "Il continue de servir les sessions depuis la zone de notification. Cliquez sur l'icône pour l'ouvrir."
        }
        Key::ChooseFolderTitle => {
            "Choisir le dossier de réception des fichiers envoyés depuis un contrôleur"
        }
        Key::TrayOpen => "Ouvrir PlanetDesk",
        Key::TrayDisableRemote => "Désactiver le contrôle à distance",
        Key::TrayEnableRemote => "Activer le contrôle à distance",
        Key::Quit => "Quitter",
        Key::ThisPc => "Cet ordinateur",
        Key::ThisPcNamed => "Cet ordinateur · {}",
        Key::MyDevices => "MES APPAREILS",
        Key::MyDevicesCount => "MES APPAREILS · {}",
        Key::NoOtherPcs => "Aucun autre PC sur ce compte pour le moment.",
        Key::Online => "En ligne",
        Key::Offline => "Hors ligne",
        Key::ThisPcSuffix => "{} · cet ordinateur",
        Key::YourAccount => "VOTRE COMPTE",
        Key::NotSignedIn => "Non connecté",
        Key::SignInHint => {
            "Connectez-vous pour que vos téléphones et vos autres PC trouvent celui-ci automatiquement."
        }
        Key::ADevice => "Un appareil",
        Key::InControl => "{} a le contrôle",
        Key::StartWithWindows => "Démarrer PlanetDesk avec Windows",
        Key::General => "GÉNÉRAL",
        Key::PreventSleep => "Empêcher la mise en veille pendant l'exécution",
        Key::CloseToTray => "Fermer la fenêtre la garde dans la zone de notification",
        Key::AllowRemoteBoot => "Autoriser le téléphone à démarrer ce PC",
        Key::NotSetControllerChooses => "Non défini - le contrôleur choisit",
        Key::ReceivedFilesFolder => "Dossier des fichiers reçus",
        Key::Open => "Ouvrir",
        Key::Security => "SÉCURITÉ",
        Key::AllowRemoteControl => "Autoriser le contrôle à distance",
        Key::AllowFileTransfer => "Autoriser le transfert de fichiers",
        Key::LockOnDisconnect => "Verrouiller le PC à la déconnexion du contrôleur",
        Key::AllowPowerControl => "Autoriser le contrôle de l'alimentation",
        Key::ConnectionPassword => "Mot de passe de connexion",
        Key::PasswordHint => "saisir, Entrée enregistre, vide efface",
        Key::AssistSection => "ASSISTANCE À DISTANCE",
        Key::AssistDeviceId => "Identifiant de l'appareil",
        Key::AssistCode => "Code à usage unique",
        Key::AssistShow => "Afficher un code",
        Key::AssistHide => "Masquer le code",
        Key::AssistRemaining => "{} min restantes",
        Key::AssistHidden => "masqué",
        Key::Change => "Modifier",
        Key::Set => "Définir",
        Key::RecentConnections => "CONNEXIONS RÉCENTES",
        Key::NoConnections => "Aucun contrôleur ne s'est encore connecté.",
        Key::SigningIn => "Connexion…",
        Key::SignInGoogle => "Se connecter avec Google",
        Key::SignOut => "Se déconnecter",
        Key::Language => "Langue",
        Key::LanguageAuto => "Automatique",
        Key::LanguageEnglish => "English",
        Key::LanguageFrench => "Français",
        Key::UnknownTime => "heure inconnue",
        Key::JustNow => "à l'instant",
        Key::MinutesAgo => "il y a {} min",
        Key::HoursAgo => "il y a {} h",
        Key::DaysAgo => "il y a {} j",
        Key::StartingUp => "Démarrage",
        Key::Listening => "En attente de contrôleurs",
        Key::SessionStarting => "Démarrage de la session",
        Key::SessionEnded => "Session terminée ({})",
        Key::Streaming => "Diffusion en cours",
        Key::LinkedAccount => "Lié à votre compte",
        Key::ListedAccount => "Répertorié dans votre compte",
        Key::WaitingGoogle => "En attente de Google…",
        Key::SessionExpired => "Session expirée : {}",
        Key::ReasonClosed => "déconnecté",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_has_both_languages() {
        // The exhaustive matches in `english` and `french` already guarantee a
        // value; this checks the two tables never accidentally share a phrase
        // for the strings that must differ.
        for key in [Key::Quit, Key::Open, Key::Security, Key::Language] {
            assert!(!tr_in(Lang::En, key).is_empty());
            assert!(!tr_in(Lang::Fr, key).is_empty());
        }
        assert_ne!(tr_in(Lang::En, Key::Quit), tr_in(Lang::Fr, Key::Quit));
        assert_ne!(tr_in(Lang::En, Key::Online), tr_in(Lang::Fr, Key::Online));
    }

    #[test]
    fn placeholders_are_filled_in_order() {
        assert_eq!(
            fill(tr_in(Lang::En, Key::InControl), "Pixel"),
            "Pixel is in control"
        );
        assert_eq!(
            fill(tr_in(Lang::Fr, Key::InControl), "Pixel"),
            "Pixel a le contrôle"
        );
        assert_eq!(
            fill(tr_in(Lang::Fr, Key::MyDevicesCount), "3"),
            "MES APPAREILS · 3"
        );
    }

    #[test]
    fn settings_codes_map_to_languages() {
        assert_eq!(Lang::from_code("en"), Some(Lang::En));
        assert_eq!(Lang::from_code("FR"), Some(Lang::Fr));
        assert_eq!(Lang::from_code("auto"), None);
    }
}
