//! Cross-platform binary detection for official local headless CLIs.
//!
//! Strictly read-only path probing: never reads, copies, or inspects any
//! credential files or keyrings.

use std::path::{Path, PathBuf};

use super::HeadlessDriver;

#[derive(Debug, Clone)]
pub struct CliDetection {
    pub driver: HeadlessDriver,
    pub installed: bool,
    pub binary_path: Option<PathBuf>,
}

/// Detect all supported local headless CLI binaries.
pub fn detect_all_drivers() -> Vec<CliDetection> {
    HeadlessDriver::ALL.into_iter().map(detect_driver).collect()
}

/// Detect one CLI binary via `PATH` plus common standard install locations.
pub fn detect_driver(driver: HeadlessDriver) -> CliDetection {
    let path = find_binary(driver.binary_name(), candidate_dirs(driver));
    CliDetection {
        driver,
        installed: path.is_some(),
        binary_path: path,
    }
}

fn find_binary(name: &str, extra_dirs: Vec<PathBuf>) -> Option<PathBuf> {
    let extensions: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".ps1", ""]
    } else {
        &[""]
    };

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if let Some(found) = check_dir(&dir, name, extensions) {
                return Some(found);
            }
        }
    }

    for dir in extra_dirs {
        if let Some(found) = check_dir(&dir, name, extensions) {
            return Some(found);
        }
    }

    None
}

fn check_dir(dir: &Path, name: &str, extensions: &[&str]) -> Option<PathBuf> {
    for ext in extensions {
        let candidate = dir.join(format!("{name}{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn candidate_dirs(driver: HeadlessDriver) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let local = PathBuf::from(local);
            if driver == HeadlessDriver::Agy {
                dirs.push(local.join("agy").join("bin"));
            }
            dirs.push(local.join("Programs").join("claude"));
        }
        if let Some(roaming) = std::env::var_os("APPDATA") {
            dirs.push(PathBuf::from(roaming).join("npm"));
        }
        if let Some(home) = std::env::var_os("USERPROFILE") {
            dirs.push(PathBuf::from(home).join(".local").join("bin"));
        }
    }
    #[cfg(not(windows))]
    {
        let _ = driver;
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            dirs.push(home.join(".local").join("bin"));
            dirs.push(home.join(".npm-global").join("bin"));
        }
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_dir_finds_exact_binary_file() {
        let tmp = std::env::temp_dir().join(format!("luna-detect-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).expect("mkdir");
        let bin = tmp.join("demo.exe");
        std::fs::write(&bin, b"stub").expect("write");
        assert_eq!(check_dir(&tmp, "demo", &[".exe", ""]), Some(bin));
        assert_eq!(check_dir(&tmp, "missing", &[".exe", ""]), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
