use std::fs;
use std::path::{Path, PathBuf};

use crate::config::atomic_write_private;
use crate::error::AppError;

use super::launcher_format::{Profile, CONFIG_NAME, MARK};

pub(super) fn root() -> PathBuf {
    super::agy_dir().join("cc-switch")
}

pub(super) fn config_path() -> PathBuf {
    root().join(CONFIG_NAME)
}

fn bin_dir() -> PathBuf {
    root().join("bin")
}

fn executable() -> PathBuf {
    bin_dir().join(if cfg!(windows) { "agy.exe" } else { "agy" })
}

pub(super) fn read_profile() -> Result<Option<Profile>, AppError> {
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(AppError::io(&path, error)),
    };
    Profile::decode(&text)
        .map(Some)
        .map_err(|error| AppError::Config(error.into()))
}

pub(super) fn is_launcher(path: &Path) -> bool {
    let expected = executable();
    path == expected
        || path
            .canonicalize()
            .ok()
            .zip(expected.canonicalize().ok())
            .is_some_and(|(a, b)| a == b)
}

/// The configuration is committed with native settings by AppWrite. Installation only
/// prepares the executable and PATH; credentials never go into PATH or a shell profile.
pub(super) fn install(native_binary: &Path) -> Result<(), AppError> {
    let binary = executable();
    let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/agy-launcher.bin"));
    let owner = root().join("managed");
    let previous = match fs::read(&binary) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(AppError::io(&binary, error)),
    };
    if previous.as_deref() != Some(bytes.as_slice()) {
        if previous.is_some() && fs::read_to_string(&owner).ok().as_deref() != Some(MARK) {
            return Err(AppError::Config(format!(
                "Antigravity launcher path is occupied by an unmanaged file: {}",
                binary.display()
            )));
        }
        atomic_write_private(&binary, bytes)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))
            .map_err(|error| AppError::io(&binary, error))?;
    }
    if fs::read_to_string(&owner).ok().as_deref() != Some(MARK) {
        atomic_write_private(&owner, MARK.as_bytes())?;
    }
    // Until the first default is committed, this launcher transparently delegates.
    // Failed account switches or file writes must not break ordinary agy launches.
    let native_path = native_binary
        .to_str()
        .ok_or_else(|| AppError::Config("Antigravity executable path is not UTF-8".into()))?;
    atomic_write_private(&root().join("native-path"), native_path.as_bytes())?;
    // Isolated homes must never register a launcher in the real user's environment.
    if !cfg!(test) && crate::config::test_home_override().is_none() {
        register_path(&bin_dir())?;
        // Terminals opened by this instance should see the same executable immediately.
        let current = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![bin_dir()];
        paths.extend(std::env::split_paths(&current).filter(|path| path != &bin_dir()));
        let path =
            std::env::join_paths(paths).map_err(|error| AppError::Config(error.to_string()))?;
        std::env::set_var("PATH", path);
    }
    Ok(())
}

#[cfg(windows)]
fn register_path(directory: &Path) -> Result<(), AppError> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
    use winreg::types::ToRegValue;
    use winreg::RegKey;
    let registry_error = |error: std::io::Error| {
        AppError::Config(format!(
            "Cannot register the Antigravity launcher in the user PATH: {error}"
        ))
    };
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey_with_flags("Environment", KEY_READ | KEY_WRITE)
        .map_err(registry_error)?;
    let before = match key.get_raw_value("Path") {
        Ok(value) => Some(value),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(registry_error(error)),
    };
    let old: String = if before.is_some() {
        key.get_value("Path").map_err(registry_error)?
    } else {
        String::new()
    };
    let directory = directory.to_string_lossy();
    let same = |item: &str| {
        item.trim()
            .trim_matches('"')
            .trim_end_matches(['/', '\\'])
            .replace('/', "\\")
            .eq_ignore_ascii_case(&directory)
    };
    let mut entries = vec![directory.to_string()];
    entries.extend(
        old.split(';')
            .filter(|item| !item.is_empty() && !same(item))
            .map(str::to_owned),
    );
    let next = entries.join(";");
    if next == old {
        return Ok(());
    }
    let backup = root().join("user-path-before.json");
    if !backup.exists() {
        let data = serde_json::json!({"path": old, "existed": before.is_some()});
        let bytes = serde_json::to_vec_pretty(&data)
            .map_err(|source| AppError::JsonSerialize { source })?;
        atomic_write_private(&backup, &bytes)?;
    }
    let mut value = next.to_reg_value();
    if let Some(before) = before {
        value.vtype = before.vtype;
    }
    key.set_raw_value("Path", &value).map_err(registry_error)?;

    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
    };
    let environment: Vec<u16> = "Environment\0".encode_utf16().collect();
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            environment.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            2000,
            std::ptr::null_mut(),
        );
    }
    Ok(())
}

#[cfg(unix)]
fn register_path(directory: &Path) -> Result<(), AppError> {
    const START: &str = "# >>> cc-switch agy persistent launcher >>>";
    const END: &str = "# <<< cc-switch agy persistent launcher <<<";
    let home = crate::config::get_home_dir();
    let quoted = super::shell_word(&directory.to_string_lossy());
    let block = format!("{START}\nexport PATH={quoted}:\"$PATH\"\n{END}\n");
    let mut profiles = vec![
        home.join(".profile"),
        home.join(".bashrc"),
        home.join(".zprofile"),
        home.join(".zshrc"),
    ];
    if home.join(".bash_profile").exists() {
        profiles.push(home.join(".bash_profile"));
    }
    for path in profiles {
        let before = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(AppError::io(&path, error)),
        };
        let next = if let Some(start) = before.find(START) {
            let end = before[start..].find(END).ok_or_else(|| {
                AppError::Config(format!("Incomplete agy PATH block: {}", path.display()))
            })? + start
                + END.len();
            format!("{}{}{}", &before[..start], block.trim_end(), &before[end..])
        } else {
            format!(
                "{}{block}",
                if before.is_empty() || before.ends_with('\n') {
                    before.clone()
                } else {
                    format!("{before}\n")
                }
            )
        };
        if next != before {
            // Preserve a first-write copy without collecting unrelated environment values in logs.
            let backup = root().join("shell-backups").join(path.file_name().unwrap());
            if !backup.exists() && path.exists() {
                atomic_write_private(&backup, before.as_bytes())?;
            }
            crate::config::write_text_file(&path, &next)?;
        }
    }
    let fish_path = home.join(".config/fish/conf.d/cc-switch-agy.fish");
    let fish_quoted = format!(
        "'{}'",
        directory
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('\'', "\\'")
    );
    let fish = format!("{START}\nfish_add_path --prepend --path {fish_quoted}\n{END}\n");
    if fish_path.exists() {
        let before =
            fs::read_to_string(&fish_path).map_err(|error| AppError::io(&fish_path, error))?;
        if !before.contains(START) {
            return Err(AppError::Config(format!(
                "Unmanaged fish startup file: {}",
                fish_path.display()
            )));
        }
    }
    crate::config::write_text_file(&fish_path, &fish)?;
    Ok(())
}
