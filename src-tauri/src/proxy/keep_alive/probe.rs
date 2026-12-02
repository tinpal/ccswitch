use crate::proxy::{
    content_encoding::get_content_encoding,
    forwarder::RequestForwarder,
    server::ProxyState,
    types::{CopilotOptimizerConfig, OptimizerConfig, RectifierConfig},
    ProxyError,
};
use crate::{app_config::AppType, provider::Provider};
use http::{header, Extensions};
use serde_json::Value;
use std::sync::Arc;

use super::{
    client_templates::{ClientKind, RequestSession},
    update, NativeClientRequest, SharedStatus,
};

pub(super) struct ProbeError {
    /// Fixed categories only: never surface a raw upstream body, URL or secret.
    pub code: &'static str,
    pub http_status: Option<u16>,
    /// Kept only for the redacted diagnostic store, never for status/tooltips.
    pub detail: Option<String>,
}

impl ProbeError {
    pub fn new(code: &'static str, http_status: Option<u16>) -> Self {
        Self {
            code,
            http_status,
            detail: None,
        }
    }

    fn from_proxy(error: ProxyError) -> Self {
        let detail = match &error {
            ProxyError::UpstreamError { body, .. } => body.clone(),
            _ => Some(error.to_string()),
        };
        let mut result = match error {
            ProxyError::UpstreamError { status, .. } => {
                Self::new("upstream_http_error", Some(status))
            }
            ProxyError::CodexOfficialLoginPaused => Self::new("official_login_paused", None),
            ProxyError::AuthError(_) => Self::new("authentication_error", None),
            ProxyError::ConfigError(_)
            | ProxyError::NoAvailableProvider
            | ProxyError::NoProvidersConfigured => Self::new("configuration_error", None),
            ProxyError::Timeout(_) => Self::new("timeout", None),
            ProxyError::ResponseBodyTooLarge(_) => Self::new("response_too_large", None),
            _ => Self::new("request_failed", None),
        };
        result.detail = detail;
        result
    }
}

pub(super) async fn request(
    state: &ProxyState,
    app: &AppType,
    provider: &Provider,
    model: &str,
    timeout: u32,
    use_minimal_prompt: bool,
    status: &SharedStatus,
    response_meta: &crate::proxy::upstream_errors::UpstreamResponseMeta,
    timing: Option<&super::latency::ProbeRequestTiming>,
) -> Result<u16, ProbeError> {
    let spec = super::session_headers::task_spec(app, provider, model).filter(|spec| {
        spec.config.enabled
            && spec.config.session_header_mode == crate::provider::SessionHeaderMode::ReuseKeepAlive
    });
    let session = spec.as_ref().map(|spec| {
        state
            .keep_alive
            .shared_session(spec)
            .unwrap_or_else(|| Arc::new(super::session_headers::SharedSession::default()))
    });
    let response = request_with_prompt(
        state,
        app,
        provider,
        model,
        timeout,
        use_minimal_prompt,
        status,
        response_meta,
        timing,
        None,
        session.as_ref().map(|session| &session.request),
        true,
        session.as_ref(),
    )
    .await?;
    if let (Some(spec), Some(session)) = (spec.as_ref(), session) {
        state.keep_alive.remember_session(spec, session);
    }
    Ok(response.status)
}

pub(super) async fn request_with_prompt(
    state: &ProxyState,
    app: &AppType,
    provider: &Provider,
    model: &str,
    timeout: u32,
    use_minimal_prompt: bool,
    status: &SharedStatus,
    response_meta: &crate::proxy::upstream_errors::UpstreamResponseMeta,
    timing: Option<&super::latency::ProbeRequestTiming>,
    test_prompt: Option<&str>,
    session: Option<&RequestSession>,
    background_keep_alive: bool,
    keep_alive_session: Option<&Arc<super::session_headers::SharedSession>>,
) -> Result<super::response::ProbeResponse, ProbeError> {
    // Manual test prompts always use the complete native/fixed template.
    let use_minimal_prompt = use_minimal_prompt && test_prompt.is_none();
    let request_model = if matches!(app, AppType::Claude) {
        crate::mode::stack::claude_models("", provider)
            .into_iter()
            .find(|entry| {
                crate::proxy::model_mapper::strip_one_m_suffix_for_upstream(&entry.upstream).trim()
                    == crate::proxy::model_mapper::strip_one_m_suffix_for_upstream(model).trim()
            })
            .map(|entry| entry.upstream)
            .unwrap_or_else(|| model.to_string())
    } else {
        model.to_string()
    };
    let client = match app {
        AppType::Claude => ClientKind::Claude,
        AppType::Codex => ClientKind::Codex,
        _ => return Err(ProbeError::new("unsupported_app", None)),
    };
    let login = super::auth::resolve(state, app, provider)
        .await
        .map_err(|code| ProbeError::new(code, None))?;
    let claude_login = login
        .as_ref()
        .is_some_and(|login| login.kind == super::auth::LoginKind::Claude);
    let bearer = claude_login
        || provider
            .settings_config
            .pointer("/env/ANTHROPIC_AUTH_TOKEN")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty());
    update(status, |s| {
        s.reason = Some("preparing_client_template".into())
    });
    let native = state
        .keep_alive
        .client_templates
        .prepare(
            client,
            &request_model,
            bearer,
            use_minimal_prompt,
            timeout,
            session,
        )
        .await;
    update(status, |s| s.reason = None);
    let mut native = native.map_err(|code| ProbeError::new(code, None))?;
    if let Some(prompt) = test_prompt {
        super::prompt::test_prompt(&mut native.body, prompt);
    }
    update(status, |s| {
        s.client_user_agent = native
            .headers
            .get(header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
    });
    // Manual checks reuse their session; each request still gets fresh turn
    // identifiers and the provider's current authentication.
    let forwarder = RequestForwarder::new(
        state.provider_router.clone(),
        timeout as u64,
        state.status.clone(),
        state.current_providers.clone(),
        state.gemini_shadow.clone(),
        state.codex_chat_history.clone(),
        state.failover_manager.clone(),
        state.app_handle.clone(),
        provider.id.clone(),
        native.session_id,
        false,
        timeout as u64,
        timeout as u64,
        RectifierConfig {
            enabled: false,
            ..Default::default()
        },
        OptimizerConfig::default(),
        CopilotOptimizerConfig {
            enabled: false,
            warmup_downgrade: false,
            ..Default::default()
        },
        0,
    )
    .stack_request(true);
    let mut probe_provider = provider.clone();
    if let Some(meta) = probe_provider.meta.as_mut() {
        // Template probes own their prompt and body. Provider body
        // overrides may contain tools, input or saved response ids intended for
        // conversations; keep only header overrides (including authentication).
        if let Some(overrides) = meta.local_proxy_request_overrides.as_mut() {
            overrides.body = None;
        }
        meta.max_output_tokens = None;
    }
    let mut extensions = Extensions::new();
    if let Some(login) = &login {
        login
            .apply(
                &mut probe_provider,
                &mut native.headers,
                &mut native.body,
                &mut extensions,
            )
            .map_err(|code| ProbeError::new(code, None))?;
    }
    extensions.insert(NativeClientRequest {
        background_keep_alive,
        session_header_mode: super::session_headers::task_spec(app, provider, model)
            .map(|spec| spec.config.session_header_mode)
            .unwrap_or_default(),
        use_minimal_prompt,
        test_prompt: test_prompt.map(str::to_owned),
        session: keep_alive_session.cloned(),
    });
    extensions.insert(response_meta.clone());
    if let Some(timing) = timing {
        extensions.insert(timing.clone());
    }
    let response = forwarder
        .forward_keep_alive(
            app,
            &probe_provider,
            &native.endpoint,
            &native.body,
            &native.headers,
            &extensions,
        )
        .await
        .map_err(|error| {
            let mut error = ProbeError::from_proxy(error);
            if let (Some(login), Some(detail)) = (&login, &mut error.detail) {
                *detail = login.redact(detail);
            }
            error
        })?;
    let http_status = response.status().as_u16();
    let encoding = get_content_encoding(response.headers());
    let is_sse = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains("text/event-stream"));
    super::response::read_complete_response(
        http_status,
        encoding,
        is_sse,
        response.bytes_stream(),
        timing,
    )
    .await
    .map_err(|error| {
        let mut result = ProbeError::new(error.code, error.http_status);
        result.detail = error.body.map(|body| {
            login
                .as_ref()
                .map_or_else(|| body.clone(), |login| login.redact(&body))
        });
        result
    })
}
