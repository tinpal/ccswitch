//! User-triggered, cancellable batches of five complete template requests.

use super::{probe, TaskSpec};
use crate::{
    app_config::AppType,
    provider::{ModelKeepAliveConfig, Provider},
    proxy::{
        server::ProxyState,
        upstream_errors::{UpstreamErrorContext, UpstreamResponseMeta},
    },
    sync_utils::MutexExt,
};
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::watch;

const REQUEST_COUNT: u8 = 5;
static BATCHES: LazyLock<Mutex<HashMap<String, watch::Sender<bool>>>> =
    LazyLock::new(Default::default);

/// Set at the transport boundary, after template capture, auth and conversion.
/// Only in-process callers can attach this extension.
#[derive(Clone, Default)]
pub(crate) struct ProbeRequestTiming(Arc<OnceLock<Instant>>);

impl ProbeRequestTiming {
    pub(crate) fn mark_sent(&self) {
        self.0.get_or_init(Instant::now);
    }

    pub(super) fn elapsed_ms(&self) -> Option<f64> {
        self.elapsed().map(|elapsed| elapsed.as_secs_f64() * 1000.0)
    }

    pub(super) fn elapsed(&self) -> Option<Duration> {
        self.0.get().map(Instant::elapsed)
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelLatencyProbeProgress {
    pub phase: &'static str,
    pub current_request: u8,
    pub completed_requests: u8,
    pub total_requests: u8,
    pub total_latency_ms: f64,
    pub request_latencies_ms: Vec<f64>,
    pub error: Option<&'static str>,
    pub http_status: Option<u16>,
}

pub(super) struct BatchGuard(String);

pub(super) fn register() -> Result<(String, watch::Receiver<bool>, BatchGuard), String> {
    let id = uuid::Uuid::new_v4().to_string();
    let (cancel, cancelled) = watch::channel(false);
    let mut batches = BATCHES.lock_recover();
    if batches.len() >= super::MAX_BACKGROUND_REQUESTS {
        return Err("probe_busy".into());
    }
    batches.insert(id.clone(), cancel);
    Ok((id.clone(), cancelled, BatchGuard(id)))
}

impl Drop for BatchGuard {
    fn drop(&mut self) {
        BATCHES.lock_recover().remove(&self.0);
    }
}

pub fn start(
    state: ProxyState,
    app: AppType,
    provider: Provider,
    model: String,
    timeout_seconds: u32,
    on_progress: impl Fn(ModelLatencyProbeProgress) -> bool + Send + 'static,
) -> Result<String, String> {
    if !matches!(app, AppType::Claude | AppType::Codex) {
        return Err("unsupported_app".into());
    }
    let model = model.trim().to_string();
    if model.is_empty() || !(1..=3600).contains(&timeout_seconds) {
        return Err("configuration_error".into());
    }
    let (id, mut cancelled, guard) = register()?;
    let log_id = format!("latency-probe:{id}");
    // Manual template probes share the existing keep-alive diagnostic category.
    // The prefix identifies them without a database migration.
    let error_log = UpstreamErrorContext::new(
        state.db.clone(),
        crate::database::UpstreamErrorSource::KeepAlive,
        app.as_str(),
        &provider,
        &model,
        log_id.clone(),
    );
    tauri::async_runtime::spawn(async move {
        let _batch = guard;
        // Pause scheduled keep-alive for this exact model while measuring it.
        let foreground = state.keep_alive.foreground_request();
        foreground.activate(app.as_str(), &provider.id, &model);
        let status = Arc::new(Mutex::new(
            TaskSpec {
                app: app.clone(),
                provider: provider.clone(),
                model: model.clone(),
                config: ModelKeepAliveConfig {
                    timeout_seconds,
                    use_minimal_prompt: true,
                    ..Default::default()
                },
                pause_reason: None,
            }
            .status(),
        ));
        let mut progress = ModelLatencyProbeProgress {
            phase: "running",
            current_request: 0,
            completed_requests: 0,
            total_requests: REQUEST_COUNT,
            total_latency_ms: 0.0,
            request_latencies_ms: Vec::new(),
            error: None,
            http_status: None,
        };
        for request_number in 1..=REQUEST_COUNT {
            if *cancelled.borrow() {
                progress.phase = "cancelled";
                break;
            }
            progress.current_request = request_number;
            if !on_progress(progress.clone()) {
                return; // Closing the editor/channel must stop all remaining work.
            }
            let timing = ProbeRequestTiming::default();
            let response_meta = UpstreamResponseMeta::default();
            let attempt_started = Instant::now();
            let result = tokio::select! {
                biased;
                _ = cancelled.changed() => {
                    // Dropping the request future closes its response stream and
                    // also kills a native template-capture process, if preparing.
                    progress.phase = "cancelled";
                    break;
                }
                result = tokio::time::timeout(
                    Duration::from_secs(timeout_seconds as u64),
                    probe::request(
                        &state, &app, &provider, &model, timeout_seconds, true,
                        &status, &response_meta, Some(&timing),
                    ),
                ) => result.unwrap_or_else(|_| Err(probe::ProbeError::new("timeout", None))),
            };
            match result {
                Ok(http_status) => {
                    let Some(elapsed) = timing.elapsed_ms() else {
                        progress.phase = "error";
                        progress.error = Some("request_failed");
                        break;
                    };
                    progress.request_latencies_ms.push(elapsed);
                    progress.completed_requests += 1;
                    progress.total_latency_ms += elapsed;
                    progress.http_status = Some(http_status);
                }
                Err(error) => {
                    // Partial/failed replies never count as complete samples.
                    progress.phase = "error";
                    progress.error = Some(error.code);
                    progress.http_status = error.http_status;
                    let elapsed = timing
                        .elapsed()
                        .unwrap_or_else(|| attempt_started.elapsed());
                    log::warn!(
                        "[Model Probe] RequestId={} Attempt={} Error={} HTTP={:?} ElapsedMs={}",
                        log_id,
                        request_number,
                        error.code,
                        error.http_status,
                        elapsed.as_millis()
                    );
                    error_log
                        .record(
                            error.http_status,
                            error.code,
                            error.detail.as_deref(),
                            response_meta.request_id(),
                            u64::from(request_number),
                            elapsed,
                        )
                        .await;
                    break;
                }
            }
        }
        if progress.completed_requests == REQUEST_COUNT {
            progress.phase = "completed";
        }
        on_progress(progress);
    });
    Ok(id)
}

pub fn cancel(batch_id: &str) {
    if let Some(cancel) = BATCHES.lock_recover().get(batch_id) {
        cancel.send_replace(true);
    }
}
