//! Login resolution for explicit probes and model discovery. Credentials stay
//! in the backend and the selected account is never switched into the live client.

use crate::{
    app_config::AppType,
    commands::CodexOAuthState,
    provider::Provider,
    proxy::server::ProxyState,
    services::{
        claude_account::{snapshot, usage},
        provider::{claude_official, codex_direct},
        subscription::{parse_claude_credentials_json, CredentialStatus},
    },
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use http::{header, Extensions, HeaderMap, HeaderValue};
use serde_json::{json, Value};
use tauri::Manager;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LoginKind {
    Codex,
    Claude,
}

/// Private extension attached only after resolving the selected managed account.
/// Network requests cannot assert this provenance using HTTP headers.
#[derive(Clone)]
pub(crate) struct CodexProbeAuth {
    pub(crate) managed_account_id: Option<String>,
}

pub(super) struct Login {
    pub kind: LoginKind,
    pub token: String,
    pub account_id: Option<String>,
    managed_account_id: Option<String>,
}

impl Login {
    pub(super) fn apply(
        &self,
        provider: &mut Provider,
        headers: &mut HeaderMap,
        body: &mut Value,
        extensions: &mut Extensions,
    ) -> Result<(), &'static str> {
        let mut bearer = HeaderValue::from_str(&format!("Bearer {}", self.token))
            .map_err(|_| "official_login_unavailable")?;
        bearer.set_sensitive(true);
        headers.remove("x-api-key");
        headers.remove("x-goog-api-key");
        headers.insert(header::AUTHORIZATION, bearer);
        let meta = provider.meta.get_or_insert_with(Default::default);
        meta.is_full_url = Some(false);
        // A saved header override must not replace the account just selected.
        if let Some(overrides) = meta.local_proxy_request_overrides.as_mut() {
            overrides.headers.retain(|name, _| {
                !matches!(
                    name.to_ascii_lowercase().as_str(),
                    "authorization" | "x-api-key" | "x-goog-api-key" | "chatgpt-account-id"
                )
            });
        }
        match self.kind {
            LoginKind::Codex => {
                meta.api_format = Some("openai_responses".into());
                let account = self
                    .account_id
                    .as_deref()
                    .ok_or("official_login_unavailable")?;
                headers.insert(
                    "chatgpt-account-id",
                    HeaderValue::from_str(account).map_err(|_| "official_login_unavailable")?,
                );
                extensions.insert(CodexProbeAuth {
                    managed_account_id: self.managed_account_id.clone(),
                });
                body["stream"] = json!(true);
                body["store"] = json!(false);
            }
            LoginKind::Claude => {
                meta.api_format = Some("anthropic".into());
                meta.api_key_field = Some("ANTHROPIC_AUTH_TOKEN".into());
                let settings = provider
                    .settings_config
                    .as_object_mut()
                    .ok_or("configuration_error")?;
                let env = settings.entry("env").or_insert_with(|| json!({}));
                let env = env.as_object_mut().ok_or("configuration_error")?;
                env.remove("ANTHROPIC_API_KEY");
                env.insert("ANTHROPIC_AUTH_TOKEN".into(), json!(self.token));
                // Login tokens are scoped to the official origin, never a saved mirror.
                env.insert(
                    "ANTHROPIC_BASE_URL".into(),
                    json!("https://api.anthropic.com"),
                );
                headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
                let mut beta = headers
                    .get("anthropic-beta")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                if !beta
                    .split(',')
                    .any(|part| part.trim() == "oauth-2025-04-20")
                {
                    if !beta.is_empty() {
                        beta.push(',');
                    }
                    beta.push_str("oauth-2025-04-20");
                }
                headers.insert(
                    "anthropic-beta",
                    HeaderValue::from_str(&beta).map_err(|_| "configuration_error")?,
                );
                if body.get("system").is_none_or(|value| {
                    value.is_null()
                        || value.as_array().is_some_and(Vec::is_empty)
                        || value.as_str().is_some_and(str::is_empty)
                }) {
                    body["system"] = json!([{"type": "text", "text": "You are Claude Code, Anthropic's official CLI for Claude."}]);
                }
            }
        }
        Ok(())
    }

    pub(super) fn redact(&self, text: &str) -> String {
        crate::redact_known_secrets_strict(text, std::slice::from_ref(&self.token))
    }
}

pub(super) async fn resolve(
    state: &ProxyState,
    app: &AppType,
    provider: &Provider,
) -> Result<Option<Login>, &'static str> {
    if matches!(app, AppType::Codex)
        && crate::proxy::providers::is_codex_official_provider(provider)
    {
        return codex_login(state, provider, false).await.map(Some);
    }
    if matches!(app, AppType::Claude)
        && claude_official::is_official(provider)
        && !provider.uses_managed_account_auth()
    {
        let explicit_key = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"]
            .iter()
            .any(|key| {
                provider
                    .settings_config
                    .get("env")
                    .and_then(|env| env.get(*key))
                    .and_then(Value::as_str)
                    .is_some_and(|v| !v.trim().is_empty())
            });
        if claude_official::bound_account(provider).is_some() || !explicit_key {
            let provider = provider.clone();
            return tokio::task::spawn_blocking(move || claude_login(&provider))
                .await
                .map_err(|_| "official_login_unavailable")?
                .map(Some);
        }
    }
    Ok(None)
}

pub(super) async fn codex_login(
    state: &ProxyState,
    provider: &Provider,
    use_default_managed: bool,
) -> Result<Login, &'static str> {
    let bound = provider
        .meta
        .as_ref()
        .and_then(|meta| meta.managed_account_id_for("codex_oauth"));
    if bound.is_some() || use_default_managed {
        let handle = state
            .app_handle
            .as_ref()
            .ok_or("official_login_unavailable")?;
        let auth = handle
            .try_state::<CodexOAuthState>()
            .ok_or("official_login_unavailable")?;
        let manager = auth.0.clone();
        let account = match bound {
            Some(id) => Some(id),
            None => manager.default_account_id().await,
        }
        .ok_or("client_auth_required")?;
        let token = manager
            .get_valid_token_for_account(&account)
            .await
            .map_err(|_| "official_login_expired")?;
        let workspace = manager
            .chatgpt_account_id_for_account(&account)
            .await
            .map_err(|_| "official_login_unavailable")?;
        return Ok(Login {
            kind: LoginKind::Codex,
            token,
            account_id: Some(workspace),
            managed_account_id: Some(account),
        });
    }
    let db = state.db.clone();
    let provider = provider.clone();
    tokio::task::spawn_blocking(move || {
        let auth = codex_direct::official_probe_login(&db, &provider)
            .map_err(|_| "official_login_unavailable")?
            .ok_or("client_auth_required")?;
        // Native Codex accepts legacy files without an auth_mode field too.
        let token = auth
            .pointer("/tokens/access_token")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .ok_or("client_auth_required")?;
        let account = auth
            .pointer("/tokens/account_id")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .ok_or("official_login_unavailable")?;
        let expired = token
            .split('.')
            .nth(1)
            .and_then(|part| URL_SAFE_NO_PAD.decode(part.trim_end_matches('=')).ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|claims| claims.get("exp").and_then(Value::as_i64))
            .is_some_and(|exp| exp <= chrono::Utc::now().timestamp());
        if expired {
            return Err("official_login_expired");
        }
        // The native client owns refresh-token rotation for an unmanaged login.
        Ok(Login {
            kind: LoginKind::Codex,
            token: token.to_string(),
            account_id: Some(account.to_string()),
            managed_account_id: None,
        })
    })
    .await
    .map_err(|_| "official_login_unavailable")?
}

fn claude_login(provider: &Provider) -> Result<Login, &'static str> {
    use snapshot::store::Slot;
    if crate::commands::tool_runs_in_wsl("claude") {
        return Err("official_login_unavailable");
    }
    let account = claude_official::bound_account(provider);
    let data_dir = crate::config::get_app_config_dir();
    let resolve_slot = || -> Result<Slot, &'static str> {
        if let Some(account) = &account {
            snapshot::account_slot(&data_dir, account).ok_or("client_auth_required")
        } else {
            let dir = crate::config::get_claude_config_dir();
            let default = Slot::default_slot();
            Ok(if dir == default.secure_dir() {
                default
            } else {
                Slot::Account(dir)
            })
        }
    };
    let read = |slot: &Slot| -> Result<_, &'static str> {
        let secret = snapshot::store::platform_store()
            .read(slot)
            .map_err(|_| "official_login_unavailable")?
            .ok_or("client_auth_required")?;
        if account.is_some() && resolve_slot()? != *slot {
            return Err("official_login_changed");
        }
        Ok(parse_claude_credentials_json(&String::from_utf8_lossy(
            &secret.to_bytes(),
        )))
    };
    let mut slot = resolve_slot()?;
    let mut credentials = read(&slot)?;
    if matches!(credentials.1, CredentialStatus::RefreshPending) {
        let key = account.as_deref().unwrap_or("probe-default-claude-login");
        let dir = match &slot {
            Slot::Default { .. } => None,
            Slot::Account(dir) => Some(dir.as_path()),
        };
        // Reuse Claude Code's own refresh lock and credential store via /usage.
        usage::refresh_via_cli(key, dir);
        slot = resolve_slot()?;
        credentials = read(&slot)?;
    }
    match credentials.1 {
        CredentialStatus::Valid => Ok(Login {
            kind: LoginKind::Claude,
            token: credentials.0.ok_or("client_auth_required")?,
            account_id: None,
            managed_account_id: None,
        }),
        CredentialStatus::Expired | CredentialStatus::RefreshPending => {
            Err("official_login_expired")
        }
        CredentialStatus::NotFound => Err("client_auth_required"),
        _ => Err("official_login_unavailable"),
    }
}
