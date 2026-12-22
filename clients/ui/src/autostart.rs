//! Launch at login, for the desktop app that lives in the tray: a Run entry
//! under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` on Windows, and
//! an XDG autostart desktop entry (`~/.config/autostart/freefall-ui.desktop`)
//! on Linux. Both point at this executable with `--hidden` so the launch only
//! puts the companion and tray in place. Other systems say so instead of
//! pretending it worked.

#[cfg(not(windows))]
use std::path::Path;
use std::path::PathBuf;

/// The executable to launch at login (the running binary).
fn exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("cannot tell where Freefall is installed: {e}"))
}

/// Whether the system login entry is currently in place.
pub fn is_on() -> bool {
    #[cfg(windows)]
    {
        let exe = match exe() {
            Ok(e) => e,
            Err(_) => return false,
        };
        let out = std::process::Command::new("reg")
            .args([
                "query",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "Freefall",
            ])
            .output();
        // The console's code page is the OEM one (GBK on a Chinese Windows),
        // so a path with non-ASCII characters only matches when decoded that way.
        out.map(|o| o.status.success() && decode_oem(&o.stdout).contains(&exe.display().to_string()))
            .unwrap_or(false)
    }
    #[cfg(target_os = "linux")]
    {
        let Ok(path) = autostart_file() else {
            return false;
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return false;
        };
        text.lines()
            .any(|l| l.starts_with("Hidden=") && l.trim() != "Hidden=true")
            || (text.contains("Exec=") && exe().map(|e| text.contains(&e.display().to_string())).unwrap_or(false))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        false
    }
}

/// Turn "open Freefall at login" on or off. Returns a plain sentence for
/// Settings (the note shown under the switch), or the error.
pub fn set(on: bool) -> Result<String, String> {
    #[cfg(windows)]
    {
        let exe = exe()?;
        let value = format!("\"{}\" --hidden", exe.display());
        let out = if on {
            std::process::Command::new("reg")
                .args([
                    "add",
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                    "/v",
                    "Freefall",
                    "/t",
                    "REG_SZ",
                    "/d",
                    &value,
                    "/f",
                ])
                .output()
        } else {
            std::process::Command::new("reg")
                .args([
                    "delete",
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                    "/v",
                    "Freefall",
                    "/f",
                ])
                .output()
        };
        let out = out.map_err(|e| format!("cannot change the login entry: {e}"))?;
        // Deleting a value that was not there is not an error for the user.
        if !on || out.status.success() {
            Ok(if on {
                "Freefall opens at login.".into()
            } else {
                "Freefall no longer opens at login.".into()
            })
        } else {
            Err(format!(
                "cannot change the login entry: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }
    #[cfg(target_os = "linux")]
    {
        let path = autostart_file()?;
        if !on {
            match std::fs::remove_file(&path) {
                Ok(()) => return Ok("Freefall no longer opens at login.".into()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok("Freefall no longer opens at login.".into());
                }
                Err(e) => return Err(format!("cannot remove {}: {e}", path.display())),
            }
        }
        let exe = exe()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        let text = format!(
            "[Desktop Entry]\nType=Application\nName=Freefall\nComment=Freefall companion and tray\nExec=\"{}\" --hidden\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
            exe.display()
        );
        std::fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        Ok("Freefall opens at login.".into())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = on;
        Err("opening at login is not supported on this system".into())
    }
}

#[cfg(windows)]
fn decode_oem(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
    // SAFETY: a plain buffer conversion with a length the API returns.
    unsafe {
        let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
        let n = MultiByteToWideChar(CP_OEMCP, flags, bytes, None);
        if n <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut wide = vec![0u16; n as usize];
        let got = MultiByteToWideChar(CP_OEMCP, flags, bytes, Some(&mut wide));
        if got <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        String::from_utf16_lossy(&wide[..got as usize])
    }
}

#[cfg(target_os = "linux")]
fn autostart_file() -> Result<PathBuf, String> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| Path::new(&h).join(".config"))
        })
        .ok_or_else(|| "no home folder for the autostart entry".to_string())?;
    Ok(base.join("autostart").join("freefall-ui.desktop"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_autostart_entry_round_trips_on_linux() {
        #[cfg(target_os = "linux")]
        {
            let dir = std::env::temp_dir().join(format!("freefall-autostart-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let prev = std::env::var_os("XDG_CONFIG_HOME");
            // SAFETY: single-threaded test section; restored below.
            unsafe {
                std::env::set_var("XDG_CONFIG_HOME", &dir);
            }
            assert!(!is_on());
            set(true).unwrap();
            assert!(is_on());
            let file = autostart_file().unwrap();
            let text = std::fs::read_to_string(&file).unwrap();
            assert!(text.contains("--hidden") && text.contains("Exec="), "{text}");
            set(false).unwrap();
            assert!(!is_on());
            assert!(!file.exists());
            set(false).unwrap(); // turning off again is fine
            match prev {
                Some(v) => unsafe { std::env::set_var("XDG_CONFIG_HOME", v) },
                None => unsafe { std::env::remove_var("XDG_CONFIG_HOME") },
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = is_on;
        }
    }
}
