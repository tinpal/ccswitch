//! Explicit model discovery using the same selected account as manual probes.

use super::auth::{self, LoginKind};
use crate::{
    app_config::AppType,
    commands::{CopilotAuthState, XaiOAuthState},
    provider::Provider,
    proxy::{providers::get_adapter, server::ProxyState},
    services::{
        codex_oauth_models,
        model_fetch::{self, FetchedModel},
    },
};
use http::HeaderValue;
use std::collections::BTreeMap;
use tauri::Manager;

pub async fn fetch(
    state: ProxyState,
    app: AppType,
    provider: Provider,
) -> Result<Vec<FetchedModel>, String> {
    if !matches!(app, AppType::Claude | AppType::Codex) {
        return Err("unsupported_app".into());
    }
    let login = if provider.is_codex_oauth() {
        Some(
            auth::codex_login(&state, &provider, true)
                .await
                .map_err(str::to_string)?,
        )
    } else {
        auth::resolve(&state, &app, &provider)
            .await
            .map_err(str::to_string)?
    };
    if let Some(login) = login {
        if login.kind == LoginKind::Codex {
            return codex_oauth_models::fetch_models_with_token(
                &login.token,
                login
                    .account_id
                    .as_deref()
                    .ok_or("official_login_unavailable")?,
            )
            .await
            .map_err(|error| model_error(&login.redact(&error)));
        }
        let headers = BTreeMap::from([
            ("authorization".into(), format!("Bearer {}", login.token)),
            ("anthropic-version".into(), "2023-06-01".into()),
            ("anthropic-beta".into(), "oauth-2025-04-20".into()),
            ("x-app".into(), "cli".into()),
        ]);
        return model_fetch::fetch_models(
            "https://api.anthropic.com",
            "",
            false,
            Some("https://api.anthropic.com/v1/models?limit=1000"),
            Some(HeaderValue::from_static(
                "claude-cli/2.1.325 (external, sdk-cli)",
            )),
            None,
            Some(&headers),
        )
        .await
        .map_err(|error| model_error(&login.redact(&error)));
    }
    if provider.is_github_copilot() {
        let handle = state
            .app_handle
            .as_ref()
            .ok_or("official_login_unavailable")?;
        let auth = handle
            .try_state::<CopilotAuthState>()
            .ok_or("official_login_unavailable")?;
        let manager = auth.0.read().await;
        let account = provider
            .meta
            .as_ref()
            .and_then(|meta| meta.managed_account_id_for("github_copilot"));
        let models = match account {
            Some(id) => manager.fetch_models_for_account(&id).await,
            None => manager.fetch_models().await,
        }
        .map_err(|_| "model_fetch_failed")?;
        return Ok(models
            .into_iter()
            .map(|model| FetchedModel {
                id: model.id,
                owned_by: Some("GitHub Copilot".into()),
            })
            .collect());
    }
    let adapter = get_adapter(&app).ok_or("unsupported_app")?;
    let base_url = adapter
        .extract_base_url(&provider)
        .map_err(|_| "configuration_error")?;
    let mut headers = BTreeMap::new();
    if provider.is_xai_oauth() {
        let handle = state
            .app_handle
            .as_ref()
            .ok_or("official_login_unavailable")?;
        let auth = handle
            .try_state::<XaiOAuthState>()
            .ok_or("official_login_unavailable")?;
        let manager = auth.0.read().await;
        let account = provider
            .meta
            .as_ref()
            .and_then(|meta| meta.managed_account_id_for("xai_oauth"));
        let token = match account {
            Some(id) => manager.get_valid_token_for_account(&id).await,
            None => manager.get_valid_token().await,
        }
        .map_err(|_| "official_login_expired")?;
        headers.insert("authorization".into(), format!("Bearer {token}"));
    } else if let Some(mut auth) = adapter.extract_auth(&provider) {
        if let Some(site) = crate::agentrouter::Site::from_active_key(&auth.api_key) {
            auth.api_key = crate::agentrouter::resolve(site, &base_url)
                .await
                .map_err(|_| "authentication_error")?;
        }
        for (name, value) in adapter
            .get_auth_headers(&auth)
            .map_err(|_| "authentication_error")?
        {
            headers.insert(
                name.to_string(),
                value
                    .to_str()
                    .map_err(|_| "configuration_error")?
                    .to_string(),
            );
        }
    }
    let meta = provider.meta.as_ref();
    if let Some(custom) = meta
        .and_then(|m| m.local_proxy_request_overrides.as_ref())
        .map(|o| &o.headers)
    {
        headers.extend(
            custom
                .iter()
                .map(|(name, value)| (name.to_ascii_lowercase(), value.clone())),
        );
    }
    let user_agent = meta
        .map(|m| m.custom_user_agent_header())
        .transpose()
        .map_err(|_| "configuration_error")?
        .flatten();
    let api_format = if matches!(app, AppType::Claude)
        && crate::proxy::providers::get_claude_api_format(&provider) == "gemini_native"
    {
        Some("google-generative-ai")
    } else {
        None
    };
    // Public-compatible endpoints may expose their catalog without a key.
    headers
        .entry("accept".into())
        .or_insert_with(|| "application/json".into());
    model_fetch::fetch_models(
        &base_url,
        "",
        meta.and_then(|m| m.is_full_url).unwrap_or(false),
        None,
        user_agent,
        api_format,
        Some(&headers),
    )
    .await
    .map_err(|error| model_error(&error))
}

fn model_error(error: &str) -> String {
    if matches!(
        error,
        "upstream_security_challenge" | "unexpected_html_response"
    ) {
        return error.to_string();
    }
    if error.contains("HTTP 401") || error.contains("HTTP 403") {
        "authentication_error"
    } else if error.contains("timeout") || error.contains("timed out") {
        "timeout"
    } else if error.contains("All candidates failed")
        || error.contains("HTTP 404")
        || error.contains("HTTP 405")
    {
        "model_list_unavailable"
    } else if error.contains("Failed to parse") {
        "invalid_response_json"
    } else {
        "model_fetch_failed"
    }
    .to_string()
}
