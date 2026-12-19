//! Port P6 OsDesktopIntegration + P4 HostCredentialStore: folder picker, file manager, autostart, secret store. One small function each; per-OS code is cfg-gated.
use std::path::{Path, PathBuf};
use std::process::Command;
use crate::i18n::t;

pub fn pick_folder(initial: Option<&Path>) -> Option<PathBuf> {
    let mut d = rfd::FileDialog::new();
    if let Some(i) = initial.filter(|p| p.is_dir()) { d = d.set_directory(i); }
    d.pick_folder()
}

pub fn open_in_file_manager(p: &Path) {
    #[cfg(target_os = "macos")] let mut c = Command::new("open");
    #[cfg(windows)] let mut c = Command::new("explorer");
    #[cfg(not(any(target_os = "macos", windows)))] let mut c = Command::new("xdg-open");
    // reap the child so it does not stay a zombie (RC9 K14)
    if let Ok(mut ch) = c.arg(p).spawn() { std::thread::spawn(move || { let _ = ch.wait(); }); }
}

fn exe() -> Result<PathBuf, String> { std::env::current_exe().map_err(|e| e.to_string()) }

// ---------------------------------------------------------------- autostart (never needs admin rights)

#[cfg(not(any(target_os = "macos", windows)))]
fn desktop_file() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("autostart/devcloud.desktop"))
}
#[cfg(target_os = "macos")]
fn plist() -> Option<PathBuf> { std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/LaunchAgents/dev.devcloud.app.plist")) }

pub fn is_autostart_enabled() -> bool {
    #[cfg(target_os = "macos")] { return plist().map_or(false, |p| p.exists()); }
    #[cfg(windows)] { return winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run").and_then(|k| k.get_value::<String, _>("DeveloperCloud")).is_ok(); }
    #[cfg(not(any(target_os = "macos", windows)))] { desktop_file().map_or(false, |p| p.exists()) }
}

pub fn set_autostart(on: bool) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let p = plist().ok_or("no HOME")?;
        if !on { return match std::fs::remove_file(&p) { Ok(()) => Ok(()), Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()), Err(e) => Err(e.to_string()) }; }
        // The v1 headless agent would start a second daemon next to the app: retire it first.
        if let Some(old) = p.with_file_name("dev.devcloud.plist").exists().then(|| p.with_file_name("dev.devcloud.plist")) {
            let uid = Command::new("id").arg("-u").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
            let _ = Command::new("launchctl").args(["bootout", &format!("gui/{uid}")]).arg(&old).status();
            let _ = std::fs::remove_file(&old);
        }
        std::fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
        let body = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>Label</key><string>dev.devcloud.app</string><key>ProgramArguments</key><array><string>{}</string></array><key>RunAtLoad</key><true/><key>ProcessType</key><string>Interactive</string></dict></plist>\n", exe()?.display());
        return std::fs::write(&p, body).map_err(|e| e.to_string());
    }
    #[cfg(windows)]
    {
        let (k, _) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run").map_err(|e| e.to_string())?;
        return if on { k.set_value("DeveloperCloud", &format!("\"{}\"", exe()?.display())).map_err(|e| e.to_string()) } else { match k.delete_value("DeveloperCloud") { Ok(()) => Ok(()), Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()), Err(e) => Err(e.to_string()) } };
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let p = desktop_file().ok_or("no HOME")?;
        if !on { return match std::fs::remove_file(&p) { Ok(()) => Ok(()), Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()), Err(e) => Err(e.to_string()) }; }
        std::fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
        // Exec quoting per the Desktop Entry spec: wrap in double quotes, escape \ " ` $
        let q = exe()?.display().to_string().replace('\\', "\\\\").replace('"', "\\\"").replace('`', "\\`").replace('$', "\\$");
        return std::fs::write(&p, format!("[Desktop Entry]\nType=Application\nName=Developer Cloud\nComment=Moves idle project folders to your archive and brings them back on open\nExec=\"{q}\"\nTerminal=false\nX-GNOME-Autostart-enabled=true\n")).map_err(|e| e.to_string());
    }
}

// ---------------------------------------------------------------- P4 secret store (zero plaintext in config/logs)

fn service(server: &str) -> String { format!("devcloud-smb:{server}") }

pub fn store_smb_password(server: &str, user: &str, pw: &str) -> Result<(), String> {
    keyring::Entry::new(&service(server), user).and_then(|e| e.set_password(pw)).map_err(|e| { eprintln!("secret store: {e}"); t("err.secret_store") })?;
    #[cfg(windows)] win_cred::write(server, user, pw)?;
    Ok(())
}

pub fn has_smb_password(server: &str, user: &str) -> bool { get_smb_password(server, user).is_some() }

pub fn get_smb_password(server: &str, user: &str) -> Option<String> { keyring::Entry::new(&service(server), user).ok()?.get_password().ok() }

pub fn delete_smb_password(server: &str, user: &str) -> Result<(), String> {
    #[cfg(windows)] win_cred::delete(server)?;
    match keyring::Entry::new(&service(server), user).and_then(|e| e.delete_credential()) { Ok(()) | Err(keyring::Error::NoEntry) => Ok(()), Err(e) => { eprintln!("secret store: {e}"); Err(t("err.secret_store")) } }
}

/// Windows reaches \\server\share with the account's Credential Manager entry of type domain password (target = server), so the same secret is written there too.
#[cfg(windows)]
mod win_cred {
    use windows_sys::Win32::Security::Credentials::{CredDeleteW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_DOMAIN_PASSWORD};
    fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() }
    pub fn write(server: &str, user: &str, pw: &str) -> Result<(), String> {
        let (mut target, mut name) = (wide(server), wide(user));
        let mut blob: Vec<u8> = pw.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        let mut c: CREDENTIALW = unsafe { std::mem::zeroed() };
        c.Type = CRED_TYPE_DOMAIN_PASSWORD; c.TargetName = target.as_mut_ptr(); c.UserName = name.as_mut_ptr();
        c.CredentialBlobSize = blob.len() as u32; c.CredentialBlob = blob.as_mut_ptr(); c.Persist = CRED_PERSIST_LOCAL_MACHINE;
        let ok = unsafe { CredWriteW(&c, 0) } != 0;
        blob.iter_mut().for_each(|b| *b = 0);
        if ok { Ok(()) } else { eprintln!("Credential Manager: {}", std::io::Error::last_os_error()); Err(crate::i18n::t("err.secret_store")) }
    }
    pub fn delete(server: &str) -> Result<(), String> {
        let t = wide(server);
        if unsafe { CredDeleteW(t.as_ptr(), CRED_TYPE_DOMAIN_PASSWORD, 0) } != 0 { return Ok(()); }
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() == Some(1168) { Ok(()) } else { eprintln!("Credential Manager: {e}"); Err(crate::i18n::t("err.secret_store")) } // ERROR_NOT_FOUND
    }
}
