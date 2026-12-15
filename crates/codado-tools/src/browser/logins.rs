//! Saved logins: a user name and password bound to one site, kept in an owner-only file in
//! codado's configuration directory (`browser-logins.json`). The browser tool types them into a
//! page of that site only, and the password never reaches the model, the transcript or a log:
//! tool results say "filled", Settings shows the last characters until the user asks to see it.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The file's name in the configuration directory.
pub const FILE_NAME: &str = "browser-logins.json";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Login {
    pub name: String,
    /// The site it may be typed into (registrable domain, or `localhost:port`).
    pub site: String,
    pub username: String,
    pub password: String,
    pub created_at: i64,
    /// Made by the agent's `new_login` (a generated password), not typed in by the user.
    #[serde(default)]
    pub generated: bool,
}

impl std::fmt::Display for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the password.
        write!(f, "{} ({} on {})", self.name, self.username, self.site)
    }
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    logins: Vec<Login>,
}

/// The store at one path. Every call reads the file anew (the daemon's settings commands and the
/// tool share it).
#[derive(Clone, Debug)]
pub struct Logins {
    path: PathBuf,
}

/// One writer at a time in this process.
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl Logins {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load(&self) -> Result<File, String> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("the saved logins file {} is damaged: {e}", self.path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(File::default()),
            Err(e) => Err(format!("could not read {}: {e}", self.path.display())),
        }
    }

    fn save(&self, file: &File) -> Result<(), String> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
        }
        let bytes = serde_json::to_vec_pretty(file).map_err(|e| e.to_string())?;
        // Replace through a private temporary file, so a crash never leaves half a file.
        let tmp = self.path.with_extension("json.tmp");
        let _ = std::fs::remove_file(&tmp);
        crate::privdir::create_private_file(&tmp, &bytes).map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| format!("could not write {}: {e}", self.path.display()))
    }

    pub fn list(&self) -> Result<Vec<Login>, String> {
        Ok(self.load()?.logins)
    }

    pub fn get(&self, name: &str) -> Result<Option<Login>, String> {
        Ok(self.load()?.logins.into_iter().find(|l| l.name.eq_ignore_ascii_case(name.trim())))
    }

    /// Adds or replaces the login named `login.name`. With `keep_password`, an existing login keeps
    /// its password when `login.password` is empty.
    pub fn put(&self, mut login: Login) -> Result<(), String> {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        login.name = login.name.trim().to_owned();
        if login.name.is_empty() || login.name.chars().count() > 80 {
            return Err("a login needs a name of 1 to 80 characters".into());
        }
        login.site = super::site::normalize_site(&login.site).ok_or("a login needs the site it is for (github.com)")?;
        let mut file = self.load()?;
        if let Some(old) = file.logins.iter().position(|l| l.name.eq_ignore_ascii_case(&login.name)) {
            if login.password.is_empty() {
                login.password = file.logins[old].password.clone();
                login.generated = file.logins[old].generated;
            }
            file.logins.remove(old);
        }
        if login.password.is_empty() {
            return Err("a new login needs a password".into());
        }
        file.logins.push(login);
        file.logins.sort_by_key(|l| l.name.to_lowercase());
        self.save(&file)
    }

    /// Adds a login whose name is not taken yet.
    pub fn add_new(&self, login: Login) -> Result<(), String> {
        if self.get(&login.name)?.is_some() {
            return Err(format!("a saved login named \"{}\" exists already: give `name` another value", login.name));
        }
        self.put(login)
    }

    pub fn remove(&self, name: &str) -> Result<bool, String> {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.load()?;
        let before = file.logins.len();
        file.logins.retain(|l| !l.name.eq_ignore_ascii_case(name.trim()));
        if file.logins.len() == before {
            return Ok(false);
        }
        self.save(&file)?;
        Ok(true)
    }

    /// A name for a new login on `site` that is not taken: `github.com`, `github.com 2`...
    pub fn free_name(&self, site: &str) -> Result<String, String> {
        let taken: Vec<String> = self.load()?.logins.into_iter().map(|l| l.name.to_lowercase()).collect();
        if !taken.contains(&site.to_lowercase()) {
            return Ok(site.to_owned());
        }
        Ok((2..).map(|n| format!("{site} {n}")).find(|n| !taken.contains(&n.to_lowercase())).unwrap_or_default())
    }
}

/// A strong password for a new account: 20 characters from letters, digits and a few symbols
/// sites accept, with at least one of each kind (some sign-up forms insist).
pub fn generate_password() -> String {
    const LOWER: &[u8] = b"abcdefghijkmnopqrstuvwxyz";
    const UPPER: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";
    const DIGITS: &[u8] = b"23456789";
    const SYMBOLS: &[u8] = b"!#%+-=?@_";
    let all: Vec<u8> = [LOWER, UPPER, DIGITS, SYMBOLS].concat();
    let mut bytes = [0u8; 64];
    rand::fill(&mut bytes[..]);
    let pick = |set: &[u8], b: u8| set[usize::from(b) % set.len()] as char;
    let mut chars: Vec<char> = vec![pick(LOWER, bytes[0]), pick(UPPER, bytes[1]), pick(DIGITS, bytes[2]), pick(SYMBOLS, bytes[3])];
    chars.extend(bytes[4..20].iter().map(|b| pick(&all, *b)));
    // Shuffle so the kinds are not always first (Fisher-Yates on the remaining random bytes).
    for i in (1..chars.len()).rev() {
        let j = usize::from(bytes[20 + i]) % (i + 1);
        chars.swap(i, j);
    }
    chars.into_iter().collect()
}

/// The last characters of a secret, for display: `…a1b2`.
pub fn hint(secret: &str) -> String {
    let n = secret.chars().count();
    if n <= 6 {
        return "…".to_owned();
    }
    format!("…{}", secret.chars().skip(n - 4).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(name: &str, site: &str, password: &str) -> Login {
        Login { name: name.into(), site: site.into(), username: "me@example.com".into(), password: password.into(), created_at: 1, generated: false }
    }

    #[test]
    fn store_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = Logins::new(dir.path().join(FILE_NAME));
        assert!(store.list().unwrap().is_empty());
        store.put(login("GitHub", "https://www.github.com/login", "hunter2hunter2")).unwrap();
        let got = store.get("github").unwrap().unwrap();
        assert_eq!(got.site, "github.com");
        assert!(!got.to_string().contains("hunter2"), "Display never shows the password");
        // An empty password keeps the old one.
        store.put(Login { username: "new@example.com".into(), ..login("github", "github.com", "") }).unwrap();
        let got = store.get("GITHUB").unwrap().unwrap();
        assert_eq!((got.username.as_str(), got.password.as_str()), ("new@example.com", "hunter2hunter2"));
        assert!(store.add_new(login("github", "github.com", "x")).unwrap_err().contains("exists already"));
        assert_eq!(store.free_name("github.com").unwrap(), "github.com");
        store.put(login("github.com", "github.com", "pw-pw-pw-pw")).unwrap();
        assert_eq!(store.free_name("github.com").unwrap(), "github.com 2");
        assert!(store.remove("github").unwrap());
        assert!(!store.remove("github").unwrap());
        assert!(store.put(login("x", "", "pw")).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(store.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "owner-only");
        }
    }

    #[test]
    fn passwords() {
        let a = generate_password();
        let b = generate_password();
        assert_eq!(a.chars().count(), 20);
        assert_ne!(a, b);
        assert!(a.chars().any(|c| c.is_ascii_lowercase()) && a.chars().any(|c| c.is_ascii_uppercase()) && a.chars().any(|c| c.is_ascii_digit()));
        assert!(a.chars().any(|c| "!#%+-=?@_".contains(c)));
        assert_eq!(hint("abcdefgh1234"), "…1234");
        assert_eq!(hint("short"), "…");
    }
}
