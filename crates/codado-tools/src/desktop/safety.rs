//! Which apps the desktop tool never acts on.
//!
//! * **Always blocked**, in every permission mode and whatever the configuration says: codado
//!   itself (a model must never answer its own permission prompts), the Windows credential and
//!   elevation prompts and lock screen, Windows Security, and password managers.
//! * **Blocked by default**: terminals, the Windows Run dialog and Task Manager ("Run new task"),
//!   where typing runs commands outside the `shell` tool's permission rules. `[desktop]
//!   allow_apps` lifts this block for the apps it names (`run` for the Run dialog).
//! * `[desktop] deny_apps` blocks more apps.
//! * **codado's own browser** (the `browser` tool's windows) is never acted on either: the agent
//!   works there through the browser tool, and a page it hands to the user (a check to solve, a
//!   sign-in) is the user's to finish with their own mouse and keys. The user's own copy of the
//!   same browser is an app like any other.

use super::backend::WindowInfo;
use codado_core::config::DesktopConfig;

/// codado's own programs: the CLI/daemon/TUI binary and the desktop app (`codado-desktop`; an
/// unpackaged development build runs as `electron` with a window titled "codado").
const CODADO: &[&str] = &["codado", "codado-desktop"];

const CREDENTIAL_UIS: &[&str] = &[
    "credentialuibroker",
    "consent",
    "logonui",
    "lockapp",
    "sechealthui",
    "securityhealthsystray",
    "securityhealthhost",
    "windowsdefender",
    "useraccountbroker",
    "pinentry",
    "pinentry-qt",
    "pinentry-gtk-2",
    "pinentry-gnome3",
    "gcr-prompter",
    "polkit-gnome-authentication-agent-1",
    "polkit-kde-authentication-agent-1",
    "ssh-askpass",
    "ksshaskpass",
    "seahorse",
    "kwalletmanager5",
    "kwalletmanager",
    // Linux lock screens and the rest of the polkit and askpass family.
    "xscreensaver",
    "xscreensaver-auth",
    "light-locker",
    "i3lock",
    "xsecurelock",
    "slock",
    "xlock",
    "xtrlock",
    "gnome-screensaver-dialog",
    "cinnamon-screensaver",
    "mate-screensaver",
    "xfce4-screensaver",
    "xfce4-screensaver-dialog",
    "polkit-mate-authentication-agent-1",
    "lxpolkit",
    "lxqt-policykit-agent",
    "xfce-polkit",
    "x11-ssh-askpass",
    "gnome-ssh-askpass",
    "lxqt-openssh-askpass",
    "kdesu",
    "kdesudo",
    "gksu",
];

const PASSWORD_MANAGERS: &[&str] = &[
    "1password",
    "bitwarden",
    "keepass",
    "keepassxc",
    "keepassx",
    "dashlane",
    "lastpass",
    "nordpass",
    "enpass",
    "roboform",
    "keeperpasswordmanager",
    "keeper",
    "proton pass",
    "protonpass",
    "passwordsafe",
    "pwsafe",
    "authy",
    "authy desktop",
    "bwdesktop",
];

/// Terminals and shells (blocked unless `[desktop] allow_apps` names them).
const TERMINALS: &[&str] = &[
    "windowsterminal",
    "wt",
    "openconsole",
    "conhost",
    "cmd",
    "powershell",
    "powershell_ise",
    "pwsh",
    "mintty",
    "bash",
    "wsl",
    "wslhost",
    "ubuntu",
    "wezterm",
    "wezterm-gui",
    "alacritty",
    "hyper",
    "tabby",
    "conemu",
    "conemu64",
    "cmder",
    "fluentterminal",
    "warp",
    "kitty",
    "putty",
    "kitty.exe",
    "gnome-terminal",
    "gnome-terminal-server",
    "kgx",
    "konsole",
    "xterm",
    "uxterm",
    "urxvt",
    "rxvt",
    "xfce4-terminal",
    "mate-terminal",
    "lxterminal",
    "qterminal",
    "terminator",
    "tilix",
    "terminology",
    "sakura",
    "guake",
    "yakuake",
    "st",
    "foot",
    "ghostty",
    "blackbox",
    "ptyxis",
    // Task Manager runs any command ("Run new task").
    "taskmgr",
];

/// Titles of the Windows Run dialog (a window of `explorer`), in the common display languages.
const RUN_DIALOG_TITLES: &[&str] = &[
    "run",
    "ausführen",
    "exécuter",
    "ejecutar",
    "executar",
    "esegui",
    "uitvoeren",
    "uruchamianie",
    "выполнить",
    "çalıştır",
    "运行",
    "執行",
    "ファイル名を指定して実行",
    "실행",
];

/// An app name as rules and checks compare it: the executable's file name without directory or
/// `.exe`, lower case (`C:\Windows\notepad.EXE` → `notepad`).
pub fn app_key(name: &str) -> String {
    let base = name.trim().trim_matches(['"', '\'']).rsplit(['\\', '/']).next().unwrap_or("").trim();
    let lower = base.to_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).trim().to_owned()
}

/// Why the tool may never act on this app, if it may not. `title` is a window title of the app
/// when one is known (it identifies a development build of codado's desktop app).
pub fn always_blocked(app: &str, title: Option<&str>) -> Option<&'static str> {
    let key = app_key(app);
    let titled_codado = title.is_some_and(|t| {
        let t = t.trim().to_lowercase();
        t == "codado" || t.starts_with("codado ") || t.starts_with("codado\u{2014}") || t.starts_with("codado -")
    });
    if CODADO.contains(&key.as_str()) || (key == "electron" && titled_codado) || titled_codado {
        return Some("it is codado itself: codado never operates its own windows (its permission prompts are yours to answer)");
    }
    if CREDENTIAL_UIS.contains(&key.as_str()) {
        return Some("it is a credential, sign-in or security prompt");
    }
    if PASSWORD_MANAGERS.contains(&key.as_str()) {
        return Some("it is a password manager");
    }
    None
}

const CODADO_BROWSER: &str = "it is codado's own browser: the agent uses it through the browser tool, and a page handed to the user is theirs to finish";

/// The process id of codado's running browser (a test may name one).
fn browser_pid() -> Option<u32> {
    #[cfg(test)]
    {
        let pid = TEST_BROWSER_PID.load(std::sync::atomic::Ordering::SeqCst);
        if pid != 0 {
            return Some(pid);
        }
    }
    crate::browser::running_pid()
}

#[cfg(test)]
pub(crate) static TEST_BROWSER_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Whether a window is codado's own browser's (see the module documentation).
pub fn codado_browser(w: &WindowInfo) -> bool {
    browser_pid().is_some_and(|pid| pid == w.pid)
}

/// Why the tool may never act on this window, if it may not: its app's rules, and codado's own
/// browser.
pub fn window_blocked(w: &WindowInfo, config: &DesktopConfig) -> Option<String> {
    if codado_browser(w) {
        return Some(CODADO_BROWSER.to_owned());
    }
    blocked(&w.app, Some(&w.title), config)
}

/// Why this app is off-limits under the configuration, if it is (see the module documentation).
pub fn blocked(app: &str, title: Option<&str>, config: &DesktopConfig) -> Option<String> {
    if let Some(why) = always_blocked(app, title) {
        return Some(why.to_owned());
    }
    let key = app_key(app);
    if config.deny_apps.iter().any(|d| app_key(d) == key) {
        return Some("the user listed it under apps codado never operates in Settings › Desktop control ([desktop] deny_apps)".to_owned());
    }
    // The Run dialog is a window of Explorer: it is told apart by its title, and lifted as `run`.
    let run_dialog = key == "explorer" && title.is_some_and(|t| RUN_DIALOG_TITLES.contains(&t.trim().to_lowercase().as_str()));
    let key = if run_dialog { "run".to_owned() } else { key };
    if (run_dialog || TERMINALS.contains(&key.as_str())) && !config.allow_apps.iter().any(|a| app_key(a) == key) {
        return Some(
            "it is a terminal or runs commands (the Run dialog, Task Manager): typing there would run commands outside the shell tool's permission rules (use the shell tool; the user can allow it in Settings › Desktop control, [desktop] allow_apps)"
                .to_owned(),
        );
    }
    None
}

/// Whether a field name looks like it holds a password or other secret (used together with the
/// accessibility flag, which some apps do not set).
pub fn secret_field_name(name: &str) -> bool {
    let n = name.to_lowercase();
    ["password", "passwort", "contraseña", "mot de passe", "senha", "passcode", "passphrase", "pass phrase", "secret key", "api key", "pin code", "security code", "cvv", "cvc", "one-time code", "2fa code"]
        .iter()
        .any(|w| n.contains(w))
        || n.split(|c: char| !c.is_alphanumeric()).any(|w| w == "pin" || w == "otp")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_keys() {
        assert_eq!(app_key(r"C:\Windows\System32\notepad.EXE"), "notepad");
        assert_eq!(app_key("Notepad"), "notepad");
        assert_eq!(app_key(" \"CalculatorApp.exe\" "), "calculatorapp");
        assert_eq!(app_key("/usr/bin/gedit"), "gedit");
    }

    #[test]
    fn blocks() {
        let cfg = DesktopConfig::default();
        assert!(always_blocked("codado.exe", None).is_some());
        assert!(always_blocked("codado-desktop", None).is_some());
        assert!(always_blocked("electron", Some("codado")).is_some());
        assert!(always_blocked("electron", Some("My app")).is_none());
        assert!(always_blocked("anything", Some("codado")).is_some());
        assert!(always_blocked("consent.exe", None).is_some());
        assert!(always_blocked("KeePassXC", None).is_some());
        assert!(always_blocked("notepad", None).is_none());
        assert!(blocked("WindowsTerminal.exe", None, &cfg).is_some());
        assert!(blocked("chrome", None, &cfg).is_none());
        assert!(blocked("code", None, &cfg).is_none());
        // The Run dialog and Task Manager run commands too; the rest of Explorer is an app.
        assert!(blocked("explorer.exe", Some("Run"), &cfg).is_some());
        assert!(blocked("explorer", Some("Ausführen"), &cfg).is_some());
        assert!(blocked("explorer", Some("Documents"), &cfg).is_none());
        assert!(blocked("explorer", None, &cfg).is_none());
        assert!(blocked("notepad", Some("Run"), &cfg).is_none());
        assert!(blocked("Taskmgr.exe", None, &cfg).is_some());
        let run_allowed = DesktopConfig { allow_apps: vec!["run".into()], ..cfg.clone() };
        assert!(blocked("explorer", Some("Run"), &run_allowed).is_none());
        let lifted = DesktopConfig { allow_apps: vec!["windowsterminal".into(), "codado".into()], deny_apps: vec!["Spotify.exe".into()], ..cfg };
        assert!(blocked("WindowsTerminal.exe", None, &lifted).is_none());
        assert!(blocked("codado", None, &lifted).is_some(), "allow_apps cannot lift an always-blocked app");
        // The TUI titles its terminal `codado`: a lifted terminal running it stays off-limits.
        assert!(blocked("WindowsTerminal.exe", Some("codado"), &lifted).is_some());
        assert!(blocked("spotify", None, &lifted).is_some());
    }

    #[test]
    fn secret_names() {
        for n in ["Password", "Enter your passcode", "PIN", "Confirm password:", "API key", "otp"] {
            assert!(secret_field_name(n), "{n}");
        }
        for n in ["File name:", "Search", "Spinner", "Pinned items", "Options"] {
            assert!(!secret_field_name(n), "{n}");
        }
    }
}
