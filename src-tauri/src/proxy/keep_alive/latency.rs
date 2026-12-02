//! Cancellable performance checks using a fixed task and complete client templates.

use super::{client_templates::RequestSession, measurements::ProbeSample, probe, TaskSpec};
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

const BENCHMARK_LINE: &str = "The quick brown fox jumps over the lazy dog.";
const BENCHMARK_LINES: usize = 32;
const BENCHMARK_PROMPT: &str = "This is a text generation speed measurement. Output the following sentence exactly 32 times, one sentence on each line:\nThe quick brown fox jumps over the lazy dog.\nOutput the sentences directly. Do not add numbering, quotes, Markdown, explanations, or any other text. Do not use tools or code. Do not abbreviate or describe the repetition.";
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
    pub samples: Vec<ProbeSample>,
    pub attempted_requests: u8,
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
    request_count: u8,
    on_progress: impl Fn(ModelLatencyProbeProgress) -> bool + Send + 'static,
) -> Result<String, String> {
    if !matches!(app, AppType::Claude | AppType::Codex) {
        return Err("unsupported_app".into());
    }
    let model = model.trim().to_string();
    if model.is_empty()
        || !(1..=3600).contains(&timeout_seconds)
        || ![5, 10, 20].contains(&request_count)
    {
        return Err("configuration_error".into());
    }
    let (id, mut cancelled, guard) = register()?;
    let log_id = format!("performance-probe:{id}");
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
        let session = RequestSession::default();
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
                    use_minimal_prompt: false,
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
            total_requests: request_count,
            total_latency_ms: 0.0,
            request_latencies_ms: Vec::new(),
            samples: Vec::new(),
            attempted_requests: 0,
            error: None,
            http_status: None,
        };
        for request_number in 1..=request_count {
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
                    probe::request_with_prompt(
                        &state, &app, &provider, &model, timeout_seconds, false,
                        &status, &response_meta, Some(&timing), Some(BENCHMARK_PROMPT),
                        Some(&session),
                        false, None,
                    ),
                ) => result.unwrap_or_else(|_| Err(probe::ProbeError::new("timeout", None))),
            };
            progress.attempted_requests += 1;
            match result {
                Ok(response) => {
                    let lines = response
                        .text
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .collect::<Vec<_>>();
                    let matched = lines.len() == BENCHMARK_LINES
                        && lines.iter().all(|line| *line == BENCHMARK_LINE);
                    let error = (!matched).then_some("benchmark_output_mismatch");
                    if matched {
                        progress
                            .request_latencies_ms
                            .push(response.metrics.elapsed_ms);
                        progress.completed_requests += 1;
                        progress.total_latency_ms += response.metrics.elapsed_ms;
                        if progress.error.is_none() {
                            progress.http_status = Some(response.status);
                        }
                    } else {
                        progress.error = error;
                        progress.http_status = Some(response.status);
                        error_log
                            .record(
                                Some(response.status),
                                "benchmark_output_mismatch",
                                None,
                                response_meta.request_id(),
                                u64::from(request_number),
                                timing
                                    .elapsed()
                                    .unwrap_or_else(|| attempt_started.elapsed()),
                            )
                            .await;
                    }
                    progress.samples.push(ProbeSample::reply(
                        usize::from(request_number),
                        response.status,
                        response.metrics,
                        error,
                    ));
                }
                Err(error) => {
                    // Keep measuring the fixed number of attempts so success
                    // rates include failures instead of hiding them in retries.
                    progress.error = Some(error.code);
                    progress.http_status = error.http_status;
                    progress.samples.push(ProbeSample::failure(
                        usize::from(request_number),
                        error.http_status,
                        error.code,
                        timing.elapsed_ms(),
                    ));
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
                    // Local auth/configuration failures are not speed samples.
                    // Avoid refreshing or resending definitively rejected keys.
                    if timing.elapsed_ms().is_none()
                        || matches!(error.http_status, Some(401 | 403 | 404))
                    {
                        break;
                    }
                }
            }
        }
        if progress.phase != "cancelled" {
            progress.phase = if progress.completed_requests > 0 {
                "completed"
            } else {
                "error"
            };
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
