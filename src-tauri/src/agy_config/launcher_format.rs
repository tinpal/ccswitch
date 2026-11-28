//! Data shared by the app and the standalone launcher. Never interpreted by a shell.

use std::collections::BTreeMap;
use std::path::PathBuf;

pub const MARK: &str = "cc-switch-agy-launcher-v1";
pub const CONFIG_NAME: &str = "launcher.conf";

pub struct Profile {
    pub provider_id: String,
    pub binary: PathBuf,
    pub api_key: String,
    pub base_url: String,
}

impl Profile {
    pub fn encode(&self) -> Result<String, &'static str> {
        let binary = self
            .binary
            .to_str()
            .ok_or("Antigravity executable path is not UTF-8")?;
        let fields = [
            ("provider", self.provider_id.as_str()),
            ("binary", binary),
            ("api_key", self.api_key.as_str()),
            ("base_url", self.base_url.as_str()),
        ];
        if fields
            .iter()
            .any(|(_, value)| value.chars().any(char::is_control))
        {
            return Err("Antigravity launcher values must be single-line text");
        }
        let mut text = format!("{MARK}\n");
        for (key, value) in fields {
            text.push_str(&format!("{key}={value}\n"));
        }
        Ok(text)
    }

    pub fn decode(text: &str) -> Result<Self, &'static str> {
        let mut lines = text.lines();
        if lines.next() != Some(MARK) || text.len() > 131_072 {
            return Err("Invalid Antigravity launcher configuration");
        }
        let mut fields = BTreeMap::new();
        for line in lines {
            let (key, value) = line
                .split_once('=')
                .ok_or("Invalid Antigravity launcher configuration")?;
            if !matches!(key, "provider" | "binary" | "api_key" | "base_url")
                || value.chars().any(char::is_control)
                || fields.insert(key, value).is_some()
            {
                return Err("Invalid Antigravity launcher configuration");
            }
        }
        let get = |key| {
            fields
                .get(key)
                .copied()
                .ok_or("Incomplete Antigravity launcher configuration")
        };
        let profile = Self {
            provider_id: get("provider")?.to_string(),
            binary: PathBuf::from(get("binary")?),
            api_key: get("api_key")?.to_string(),
            base_url: get("base_url")?.to_string(),
        };
        if profile.provider_id.is_empty()
            || !profile.binary.is_absolute()
            || (profile.api_key.is_empty() && !profile.base_url.is_empty())
        {
            return Err("Invalid Antigravity launcher configuration");
        }
        Ok(profile)
    }
}
