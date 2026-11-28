//! Small, dependency-free console executable embedded by build.rs.
//! Arguments, cwd, standard streams and exit status belong to the real agy.

#[path = "launcher_format.rs"]
mod format;

use std::path::Path;
use std::process::Command;

fn run() -> Result<i32, Box<dyn std::error::Error>> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let directory = executable
        .parent()
        .and_then(Path::parent)
        .ok_or("Cannot locate the Antigravity launcher configuration")?;
    let profile =
        match std::fs::read_to_string(directory.join(format::CONFIG_NAME)) {
            Ok(text) => Some(format::Profile::decode(&text)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return Err(
                "Cannot read the Antigravity launcher configuration; set a default in CC Switch"
                    .into(),
            ),
        };
    let original = match &profile {
        Some(profile) => {
            let _ = profile.encode()?;
            profile.binary.clone()
        }
        None => std::path::PathBuf::from(std::fs::read_to_string(directory.join("native-path"))?),
    };
    let binary = original.canonicalize().map_err(|_| {
        "Antigravity CLI is missing; install agy and set its default again in CC Switch"
    })?;
    if binary == executable {
        return Err("The Antigravity launcher cannot launch itself".into());
    }
    let mut command = Command::new(binary);
    command.args(std::env::args_os().skip(1));
    command.env_remove("CC_SWITCH_AGY_USE_PROCESS_ENV");
    if let Some(profile) = profile.filter(|_| {
        std::env::var_os("CC_SWITCH_AGY_USE_PROCESS_ENV").as_deref()
            != Some(std::ffi::OsStr::new("1"))
    }) {
        for key in ["GEMINI_API_KEY", "GOOGLE_GEMINI_BASE_URL", "GEMINI_MODEL"] {
            command.env_remove(key);
        }
        if !profile.api_key.is_empty() {
            command.env("GEMINI_API_KEY", &profile.api_key);
        }
        if !profile.base_url.is_empty() {
            command.env("GOOGLE_GEMINI_BASE_URL", &profile.base_url);
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec().into())
    }
    #[cfg(windows)]
    {
        // Handle Ctrl-C in the child, and keep the parent alive to collect its exit code.
        unsafe extern "system" fn control(kind: u32) -> i32 {
            i32::from(kind == 0 || kind == 1)
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn SetConsoleCtrlHandler(
                handler: Option<unsafe extern "system" fn(u32) -> i32>,
                add: i32,
            ) -> i32;
        }
        unsafe {
            SetConsoleCtrlHandler(Some(control), 1);
        }
        Ok(command.status()?.code().unwrap_or(1))
    }
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("CC Switch Antigravity launcher: {error}");
            std::process::exit(1);
        }
    }
}
