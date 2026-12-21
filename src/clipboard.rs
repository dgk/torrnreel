use anyhow::{Context, Result, anyhow};
use std::path::Path;

/// Copies an existing file on disk onto the OS clipboard as a file reference (`CF_HDROP` on Windows, POSIX file on macOS).
pub fn copy_file_to_clipboard(path: &Path) -> Result<()> {
    if !path.is_file() {
        return Err(anyhow!(
            "Clipboard target file does not exist: {}",
            path.display()
        ));
    }

    #[cfg(windows)]
    {
        copy_file_windows(path)
    }

    #[cfg(target_os = "macos")]
    {
        copy_file_macos(path)
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = path;
        Err(anyhow!(
            "File clipboard copy is only supported on Windows and macOS"
        ))
    }
}

#[cfg(windows)]
fn copy_file_windows(path: &Path) -> Result<()> {
    let canonical = std::fs::canonicalize(path)
        .with_context(|| format!("failed to canonicalize {}", path.display()))?;
    let path_str = normalize_windows_clipboard_path(&canonical);
    let paths = [path_str.as_str()];

    let mut last_err = None;
    for attempt in 0..3 {
        match set_windows_clipboard_file_list(&paths) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_err = Some(err);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
            }
        }
    }

    Err(anyhow!(
        "failed to copy file to Windows clipboard: {}",
        last_err.unwrap_or_else(|| "unknown clipboard error".to_string())
    ))
}

#[cfg(windows)]
fn set_windows_clipboard_file_list(paths: &[&str]) -> std::result::Result<(), String> {
    let _clip = clipboard_win::Clipboard::new_attempts(10).map_err(|err| err.to_string())?;
    clipboard_win::raw::set_file_list_with(paths, clipboard_win::options::DoClear)
        .map_err(|err| err.to_string())
}

/// Strips Windows `\\?\` verbatim prefixes produced by `std::fs::canonicalize` so Shell `CF_HDROP` consumers accept the path.
#[cfg(any(windows, test))]
fn normalize_windows_clipboard_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.into_owned()
    }
}

#[cfg(target_os = "macos")]
fn copy_file_macos(path: &Path) -> Result<()> {
    let canonical = std::fs::canonicalize(path)
        .with_context(|| format!("failed to canonicalize {}", path.display()))?;
    let output = std::process::Command::new("osascript")
        .arg("-e")
        .arg("on run argv")
        .arg("-e")
        .arg("set the clipboard to POSIX file (item 1 of argv)")
        .arg("-e")
        .arg("end run")
        .arg(&canonical)
        .output()
        .context("failed to invoke osascript for clipboard file copy")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!(
            "osascript clipboard copy failed ({}): {}",
            output.status,
            stderr.trim()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn copy_file_to_clipboard_rejects_missing_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let missing = dir.path().join("missing.mp4");
        let err = copy_file_to_clipboard(&missing).unwrap_err();
        assert!(err.to_string().contains("does not exist"));
    }

    #[test]
    fn normalize_windows_clipboard_path_strips_verbatim_prefixes() {
        assert_eq!(
            normalize_windows_clipboard_path(&PathBuf::from(r"\\?\D:\clips\sample.mp4")),
            r"D:\clips\sample.mp4"
        );
        assert_eq!(
            normalize_windows_clipboard_path(&PathBuf::from(r"\\?\UNC\nas\share\sample.mp4")),
            r"\\nas\share\sample.mp4"
        );
        assert_eq!(
            normalize_windows_clipboard_path(&PathBuf::from(r"D:\clips\sample.mp4")),
            r"D:\clips\sample.mp4"
        );
    }
}
