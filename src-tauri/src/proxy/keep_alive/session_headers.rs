use super::{
    client_templates::RequestSession, foreground_key, KeepAliveRuntime, TaskKey, TaskSpec,
};
use crate::{
    app_config::AppType,
    provider::{ModelKeepAliveConfig, Provider, SessionHeaderMode},
};
use http::{HeaderMap, HeaderValue};
use std::sync::{Arc, OnceLock};

const SESSION_HEADERS: [&str; 3] = ["session-id", "session_id", "x-claude-code-session-id"];

#[derive(Debug, Default)]
pub(in crate::proxy) struct SharedSession {
    pub(super) request: RequestSession,
    headers: OnceLock<HeaderMap>,
}

impl SharedSession {
    /// The first outbound probe determines which session header names to reuse.
    pub fn apply_to_probe(&self, app: &AppType, headers: &mut HeaderMap) {
        let saved = self.headers.get_or_init(|| {
            let mut saved = HeaderMap::new();
            let value = HeaderValue::from_str(&self.request.session_id)
                .expect("generated session UUID is a valid header");
            for name in SESSION_HEADERS {
                if headers.contains_key(name) {
                    saved.insert(name, value.clone());
                }
            }
            if saved.is_empty() {
                let name = match app {
                    AppType::Claude => "x-claude-code-session-id",
                    _ => "session_id",
                };
                saved.insert(name, value);
            }
            saved
        });
        replace(headers, saved);
    }

    fn apply_to_conversation(&self, headers: &mut HeaderMap) {
        if let Some(saved) = self.headers.get() {
            replace(headers, saved);
        }
    }
}

pub(super) struct SessionEntry {
    fingerprint: [u8; 32],
    session: Arc<SharedSession>,
}

pub(in crate::proxy) fn strip(headers: &mut HeaderMap) {
    for name in SESSION_HEADERS {
        headers.remove(name);
    }
}

fn replace(headers: &mut HeaderMap, session_headers: &HeaderMap) {
    strip(headers);
    headers.extend(session_headers.clone());
}

pub(super) fn task_spec(app: &AppType, provider: &Provider, model: &str) -> Option<TaskSpec> {
    let key = foreground_key(app.as_str(), &provider.id, model);
    let matches =
        |candidate: &str| foreground_key(app.as_str(), &provider.id, candidate).2 == key.2;
    let (model, config) = match app {
        AppType::Claude => {
            let row = provider
                .meta
                .as_ref()?
                .stack_models
                .as_ref()?
                .iter()
                .find(|row| matches(&row.model))?;
            (row.model.trim().to_string(), row.keep_alive.clone()?)
        }
        AppType::Codex => {
            let row = provider
                .settings_config
                .pointer("/modelCatalog/models")?
                .as_array()?
                .iter()
                .find(|row| {
                    row.get("model")
                        .and_then(|m| m.as_str())
                        .is_some_and(matches)
                })?;
            let config: ModelKeepAliveConfig =
                serde_json::from_value(row.get("keepAlive")?.clone()).ok()?;
            (row.get("model")?.as_str()?.trim().to_string(), config)
        }
        _ => return None,
    };
    config.validate().ok()?;
    Some(TaskSpec {
        app: app.clone(),
        provider: provider.clone(),
        model,
        config,
        pause_reason: None,
    })
}

impl KeepAliveRuntime {
    pub(super) fn shared_session(&self, spec: &TaskSpec) -> Option<Arc<SharedSession>> {
        if !spec.config.enabled
            || spec.config.session_header_mode != SessionHeaderMode::ReuseKeepAlive
        {
            return None;
        }
        let key = foreground_key(spec.app.as_str(), &spec.provider.id, &spec.model);
        let fingerprint = spec.fingerprint();
        self.shared_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .filter(|entry| entry.fingerprint == fingerprint)
            .map(|entry| Arc::clone(&entry.session))
    }

    /// Reserve the session before preparing any probe, including parallel retries.
    pub(super) fn get_or_create_shared_session(
        &self,
        spec: &TaskSpec,
    ) -> Option<Arc<SharedSession>> {
        if !spec.config.enabled
            || spec.config.session_header_mode != SessionHeaderMode::ReuseKeepAlive
        {
            return None;
        }
        let key = foreground_key(spec.app.as_str(), &spec.provider.id, &spec.model);
        let fingerprint = spec.fingerprint();
        let mut sessions = self
            .shared_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = sessions
            .get(&key)
            .filter(|entry| entry.fingerprint == fingerprint)
        {
            return Some(Arc::clone(&entry.session));
        }
        let session = Arc::new(SharedSession::default());
        sessions.insert(
            key,
            SessionEntry {
                fingerprint,
                session: Arc::clone(&session),
            },
        );
        Some(session)
    }

    pub(super) fn forget_session(&self, key: &TaskKey) {
        let key = foreground_key(&key.0, &key.1, &key.2);
        self.shared_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
    }

    pub(super) fn clear_sessions(&self) {
        self.shared_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    pub(in crate::proxy) fn apply_session_headers(
        &self,
        app: &AppType,
        provider: &Provider,
        model: &str,
        headers: &mut HeaderMap,
    ) {
        let Some(spec) = task_spec(app, provider, model) else {
            return;
        };
        match spec.config.session_header_mode {
            SessionHeaderMode::StripAll => strip(headers),
            SessionHeaderMode::ReuseKeepAlive => {
                if let Some(session) = self.shared_session(&spec) {
                    session.apply_to_conversation(headers);
                }
            }
            SessionHeaderMode::Preserve | SessionHeaderMode::StripKeepAlive => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{ClaudeStackModel, ProviderMeta};
    use serde_json::json;

    fn provider(app: &AppType, mode: SessionHeaderMode) -> Provider {
        let config = ModelKeepAliveConfig {
            enabled: true,
            session_header_mode: mode,
            ..Default::default()
        };
        let mut provider = Provider::with_id("provider-a".into(), "Test".into(), json!({}), None);
        match app {
            AppType::Claude => {
                provider.meta = Some(ProviderMeta {
                    stack_models: Some(vec![ClaudeStackModel {
                        model: "model-a[1m]".into(),
                        keep_alive: Some(config),
                        ..Default::default()
                    }]),
                    ..Default::default()
                });
            }
            AppType::Codex => {
                provider.settings_config = json!({"modelCatalog": {"models": [{
                    "model": "model-a", "keepAlive": config
                }]}});
            }
            _ => unreachable!(),
        }
        provider
    }

    fn client_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        for name in SESSION_HEADERS {
            headers.insert(name, HeaderValue::from_static("client-session"));
        }
        headers.insert(
            "authorization",
            HeaderValue::from_static("Bearer client-key"),
        );
        headers
    }

    #[test]
    fn session_modes_round_trip_and_old_configs_keep_the_default() {
        let legacy: ModelKeepAliveConfig =
            serde_json::from_value(json!({"enabled": true})).unwrap();
        assert_eq!(
            legacy.session_header_mode,
            SessionHeaderMode::StripKeepAlive
        );
        for mode in [
            SessionHeaderMode::StripKeepAlive,
            SessionHeaderMode::ReuseKeepAlive,
            SessionHeaderMode::StripAll,
        ] {
            for app in [AppType::Claude, AppType::Codex] {
                let provider = provider(&app, mode);
                let exported = serde_json::to_value(&provider).unwrap();
                let imported: Provider = serde_json::from_value(exported).unwrap();
                assert_eq!(
                    task_spec(&app, &imported, "model-a")
                        .unwrap()
                        .config
                        .session_header_mode,
                    mode
                );
            }
        }
        assert!(serde_json::from_value::<ModelKeepAliveConfig>(
            json!({"sessionHeaderMode": "unknown"})
        )
        .is_err());
    }

    #[test]
    fn probes_share_the_session_before_any_response_and_conversations_reuse_it() {
        for app in [AppType::Claude, AppType::Codex] {
            let runtime = KeepAliveRuntime::default();
            let provider = provider(&app, SessionHeaderMode::ReuseKeepAlive);
            let spec = task_spec(&app, &provider, "model-a").unwrap();
            let mut foreground = client_headers();
            runtime.apply_session_headers(&app, &provider, "model-a", &mut foreground);
            assert_eq!(foreground, client_headers());

            let first = runtime.get_or_create_shared_session(&spec).unwrap();
            let concurrent = runtime.get_or_create_shared_session(&spec).unwrap();
            assert!(Arc::ptr_eq(&first, &concurrent));

            runtime.apply_session_headers(&app, &provider, "model-a", &mut foreground);
            assert_eq!(foreground, client_headers());

            let mut background = client_headers();
            first.apply_to_probe(&app, &mut background);
            runtime.apply_session_headers(&app, &provider, "model-a", &mut foreground);
            assert_eq!(foreground, background);
            assert_eq!(foreground["authorization"], "Bearer client-key");

            let mut concurrent_headers = HeaderMap::new();
            concurrent.apply_to_probe(&app, &mut concurrent_headers);
            for name in SESSION_HEADERS {
                assert_eq!(concurrent_headers[name], first.request.session_id);
            }
        }
    }

    #[test]
    fn fixed_templates_gain_a_shared_session_header() {
        for (app, name) in [
            (AppType::Claude, "x-claude-code-session-id"),
            (AppType::Codex, "session_id"),
        ] {
            let session = SharedSession::default();
            let mut headers = HeaderMap::new();
            session.apply_to_probe(&app, &mut headers);
            assert_eq!(headers[name], session.request.session_id);
            assert_eq!(headers.len(), 1);
        }
    }

    #[test]
    fn strip_all_removes_aliases_after_custom_overrides_and_switches_back() {
        for app in [AppType::Claude, AppType::Codex] {
            let runtime = KeepAliveRuntime::default();
            let strip_provider = provider(&app, SessionHeaderMode::StripAll);
            let mut headers = client_headers();
            runtime.apply_session_headers(&app, &strip_provider, "model-a", &mut headers);
            assert_eq!(headers.len(), 1);
            assert_eq!(headers["authorization"], "Bearer client-key");
            let legacy = provider(&app, SessionHeaderMode::StripKeepAlive);
            headers = client_headers();
            runtime.apply_session_headers(&app, &legacy, "model-a", &mut headers);
            assert_eq!(headers, client_headers());
        }
    }

    #[test]
    fn shared_identity_is_scoped_and_invalidated_by_configuration_changes() {
        let app = AppType::Claude;
        let runtime = KeepAliveRuntime::default();
        let mut provider = provider(&app, SessionHeaderMode::ReuseKeepAlive);
        let spec = task_spec(&app, &provider, "model-a").unwrap();
        let session = runtime.get_or_create_shared_session(&spec).unwrap();
        session.apply_to_probe(&app, &mut HeaderMap::new());

        let mut headers = client_headers();
        runtime.apply_session_headers(&AppType::Codex, &provider, "model-a", &mut headers);
        runtime.apply_session_headers(&app, &provider, "model-b", &mut headers);
        provider.id = "provider-b".into();
        runtime.apply_session_headers(&app, &provider, "model-a", &mut headers);
        assert_eq!(headers, client_headers());

        provider.id = "provider-a".into();
        provider.settings_config = json!({"env": {"ANTHROPIC_AUTH_TOKEN": "changed-key"}});
        runtime.apply_session_headers(&app, &provider, "model-a", &mut headers);
        assert_eq!(headers, client_headers());
        runtime.forget_session(&spec.key());
        assert!(runtime.shared_session(&spec).is_none());
    }

    #[tokio::test]
    async fn session_header_modes_reach_the_upstream_through_normal_forwarding() {
        use crate::{
            database::Database,
            provider::LocalProxyRequestOverrides,
            proxy::{
                forwarder::{ForwardBody, RequestForwarder},
                keep_alive::{fixed_templates, NativeClientRequest},
                server::ProxyState,
                types::{CopilotOptimizerConfig, OptimizerConfig, RectifierConfig},
            },
        };
        use axum::{routing::post, Json, Router};
        use bytes::Bytes;
        use http::{Extensions, Method, StatusCode};

        let captured = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let handler = {
            let captured = captured.clone();
            move |headers: HeaderMap, Json(body): Json<serde_json::Value>| {
                let captured = captured.clone();
                async move {
                    captured.lock().await.push((headers, body));
                    Json(
                        json!({"type": "message", "content": [{"type": "text", "text": "OK"}], "stop_reason": "end_turn"}),
                    )
                }
            }
        };
        let upstream = Router::new()
            .route("/v1/messages", post(handler.clone()))
            .route("/v1/responses", post(handler));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

        for app in [AppType::Claude, AppType::Codex] {
            for mode in [
                SessionHeaderMode::StripKeepAlive,
                SessionHeaderMode::ReuseKeepAlive,
                SessionHeaderMode::StripAll,
            ] {
                let state = ProxyState::for_test(Arc::new(Database::memory().unwrap()));
                let mut provider = provider(&app, mode);
                match app {
                    AppType::Claude => {
                        provider.settings_config["env"] = json!({
                            "ANTHROPIC_BASE_URL": format!("http://{address}"),
                            "ANTHROPIC_AUTH_TOKEN": "upstream-key"
                        });
                    }
                    AppType::Codex => {
                        provider.settings_config["base_url"] =
                            json!(format!("http://{address}/v1"));
                        provider.settings_config["auth"] =
                            json!({"OPENAI_API_KEY": "upstream-key"});
                    }
                    _ => unreachable!(),
                }
                provider
                    .meta
                    .get_or_insert_with(Default::default)
                    .local_proxy_request_overrides = Some(LocalProxyRequestOverrides {
                    headers: SESSION_HEADERS
                        .into_iter()
                        .map(|name| (name.into(), "custom-session".into()))
                        .collect(),
                    body: None,
                });
                let forwarder = RequestForwarder::new(
                    state.provider_router.clone(),
                    10,
                    state.status.clone(),
                    state.current_providers.clone(),
                    state.gemini_shadow.clone(),
                    state.codex_chat_history.clone(),
                    state.failover_manager.clone(),
                    None,
                    provider.id.clone(),
                    "client-session".into(),
                    true,
                    10,
                    10,
                    RectifierConfig {
                        enabled: false,
                        ..Default::default()
                    },
                    OptimizerConfig::default(),
                    CopilotOptimizerConfig {
                        enabled: false,
                        ..Default::default()
                    },
                    0,
                )
                .stack_request(true)
                .foreground_tracker(state.keep_alive.clone());
                let client = match app {
                    AppType::Claude => super::super::client_templates::ClientKind::Claude,
                    _ => super::super::client_templates::ClientKind::Codex,
                };
                let (endpoint, _, mut body) = fixed_templates::build(client, "model-a", false);
                body["stream"] = json!(false);
                let spec = task_spec(&app, &provider, "model-a").unwrap();
                let session = state.keep_alive.get_or_create_shared_session(&spec);
                let mut extensions = Extensions::new();
                extensions.insert(NativeClientRequest {
                    background_keep_alive: true,
                    session_header_mode: mode,
                    use_minimal_prompt: false,
                    test_prompt: None,
                    session: session.clone(),
                });
                let background = forwarder
                    .forward_keep_alive(
                        &app,
                        &provider,
                        endpoint,
                        &body,
                        &client_headers(),
                        &extensions,
                    )
                    .await
                    .unwrap();
                assert_eq!(background.status(), StatusCode::OK);
                let (background_headers, _) = captured.lock().await.pop().unwrap();
                if let Some(session) = session {
                    for name in SESSION_HEADERS {
                        assert_eq!(background_headers[name], session.request.session_id);
                    }
                } else {
                    for name in SESSION_HEADERS {
                        assert!(!background_headers.contains_key(name));
                    }
                }
                drop(background);

                let bytes = Bytes::from(serde_json::to_vec(&body).unwrap());
                let foreground = forwarder
                    .forward_with_retry(
                        &app,
                        Method::POST,
                        endpoint,
                        ForwardBody::from_parsed(body.clone(), bytes),
                        client_headers(),
                        Extensions::new(),
                        &[provider.clone()],
                    )
                    .await
                    .unwrap_or_else(|error| panic!("{}", error.error));
                assert_eq!(foreground.response.status(), StatusCode::OK);
                let (foreground_headers, foreground_body) = captured.lock().await.pop().unwrap();
                for name in SESSION_HEADERS {
                    match mode {
                        SessionHeaderMode::ReuseKeepAlive => {
                            assert_eq!(foreground_headers[name], background_headers[name])
                        }
                        SessionHeaderMode::StripAll => {
                            assert!(!foreground_headers.contains_key(name))
                        }
                        SessionHeaderMode::Preserve | SessionHeaderMode::StripKeepAlive => {
                            assert_eq!(foreground_headers[name], "custom-session")
                        }
                    }
                }
                assert_eq!(foreground_headers["authorization"], "Bearer upstream-key");
                assert_eq!(foreground_body["messages"], body["messages"]);
                assert_eq!(foreground_body["input"], body["input"]);
                drop(foreground);

                let mut extensions = Extensions::new();
                extensions.insert(NativeClientRequest {
                    background_keep_alive: false,
                    session_header_mode: mode,
                    use_minimal_prompt: false,
                    test_prompt: None,
                    session: None,
                });
                let manual = forwarder
                    .forward_keep_alive(
                        &app,
                        &provider,
                        endpoint,
                        &body,
                        &client_headers(),
                        &extensions,
                    )
                    .await
                    .unwrap();
                assert_eq!(manual.status(), StatusCode::OK);
                let (manual_headers, _) = captured.lock().await.pop().unwrap();
                for name in SESSION_HEADERS {
                    assert_eq!(manual_headers[name], "custom-session");
                }
            }
        }
        server.abort();
    }
}
