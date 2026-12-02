//! ModelTrace challenge transport. Fingerprints are calculated in a local worker.

use super::{
    client_templates::RequestSession, latency, measurements::ProbeSample, probe, TaskSpec,
};
use crate::{
    app_config::AppType,
    provider::{ModelKeepAliveConfig, Provider},
    proxy::{
        server::ProxyState,
        upstream_errors::{UpstreamErrorContext, UpstreamResponseMeta},
    },
};
use futures::{stream::FuturesUnordered, StreamExt};
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

const TARGET: usize = 3;
const MAX_ATTEMPTS: usize = 6;
// Shared across all fingerprint models; retries do not raise network concurrency.
static REQUEST_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(10);
static NUMBERS: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"[0-9]+").unwrap());
static LETTERS: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\p{L}").unwrap());

#[derive(Clone, Deserialize)]
pub struct Challenge {
    pub prompt: String,
    pub expected_count: u32,
}

#[derive(Clone, Serialize)]
pub struct FingerprintOutput {
    pub text: String,
    pub expected_count: u32,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttemptError {
    pub attempt: usize,
    pub code: &'static str,
    pub http_status: Option<u16>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FingerprintProgress {
    pub phase: &'static str,
    pub current_request: usize,
    pub completed_requests: usize,
    pub total_requests: usize,
    /// Sum of valid sample request durations; concurrent samples remain additive.
    pub total_latency_ms: f64,
    pub request_latencies_ms: Vec<f64>,
    pub samples: Vec<ProbeSample>,
    pub error: Option<&'static str>,
    pub http_status: Option<u16>,
    pub outputs: Vec<FingerprintOutput>,
    pub attempted_requests: usize,
    pub max_attempts: usize,
    pub attempt_errors: Vec<AttemptError>,
}

// Same longest-run parser as ModelTrace's browser engine: letters split runs,
// values outside 1..355 are ignored. Never count numbers in the echoed preamble.
fn parsed_count(text: &str) -> usize {
    let (mut longest, mut current, mut previous_end) = (0, 0, 0);
    for found in NUMBERS.find_iter(text) {
        if current > 0 && LETTERS.is_match(&text[previous_end..found.start()]) {
            longest = longest.max(current);
            current = 0;
        }
        if found
            .as_str()
            .parse::<u32>()
            .ok()
            .is_some_and(|value| (1..=355).contains(&value))
        {
            current += 1;
        }
        previous_end = found.end();
    }
    longest.max(current)
}

pub fn start(
    state: ProxyState,
    app: AppType,
    provider: Provider,
    model: String,
    timeout_seconds: u32,
    challenges: Vec<Challenge>,
    on_progress: impl Fn(FingerprintProgress) -> bool + Send + 'static,
) -> Result<String, String> {
    let model = model.trim().to_string();
    if !matches!(app, AppType::Claude | AppType::Codex) {
        return Err("unsupported_app".into());
    }
    if model.is_empty()
        || !(1..=3600).contains(&timeout_seconds)
        || challenges.len() != MAX_ATTEMPTS
        || challenges.iter().any(|challenge| {
            challenge.prompt.is_empty()
                || challenge.prompt.len() > 8192
                || !(308..=342).contains(&challenge.expected_count)
        })
    {
        return Err("configuration_error".into());
    }
    let (id, mut cancelled, guard) = latency::register()?;
    let log_id = format!("fingerprint-probe:{id}");
    let error_log = Arc::new(UpstreamErrorContext::new(
        state.db.clone(),
        crate::database::UpstreamErrorSource::KeepAlive,
        app.as_str(),
        &provider,
        &model,
        log_id.clone(),
    ));
    tauri::async_runtime::spawn(async move {
        let _batch = guard;
        let session = RequestSession::default();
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
        let mut progress = FingerprintProgress {
            phase: "running",
            current_request: 0,
            completed_requests: 0,
            total_requests: TARGET,
            total_latency_ms: 0.0,
            request_latencies_ms: Vec::new(),
            samples: Vec::new(),
            error: None,
            http_status: None,
            outputs: Vec::new(),
            attempted_requests: 0,
            max_attempts: MAX_ATTEMPTS,
            attempt_errors: Vec::new(),
        };
        let mut next = 0;
        let mut in_flight = FuturesUnordered::new();
        loop {
            if *cancelled.borrow() {
                progress.phase = "cancelled";
                break;
            }
            // Give the first valid request a chance to populate the input cache
            // before collecting the remaining independent samples in parallel.
            // It counts toward TARGET; no extra warm-up request is sent.
            let concurrency = if progress.outputs.is_empty() {
                1
            } else {
                TARGET
            };
            while next < MAX_ATTEMPTS
                && in_flight.len() < concurrency
                && progress.outputs.len() + in_flight.len() < TARGET
            {
                let index = next;
                next += 1;
                let challenge = challenges[index].clone();
                let state = state.clone();
                let app = app.clone();
                let provider = provider.clone();
                let model = model.clone();
                let status = status.clone();
                let error_log = error_log.clone();
                let log_id = log_id.clone();
                let session = session.clone();
                in_flight.push(async move {
                    let permit = REQUEST_SLOTS
                        .acquire()
                        .await
                        .expect("static semaphore remains open");
                    let timing = latency::ProbeRequestTiming::default();
                    let response_meta = UpstreamResponseMeta::default();
                    let attempt_started = Instant::now();
                    let result = tokio::time::timeout(
                        Duration::from_secs(timeout_seconds as u64),
                        probe::request_with_prompt(
                            &state,
                            &app,
                            &provider,
                            &model,
                            timeout_seconds,
                            false,
                            &status,
                            &response_meta,
                            Some(&timing),
                            Some(&challenge.prompt),
                            Some(&session),
                            false,
                            None,
                        ),
                    )
                    .await
                    .unwrap_or_else(|_| Err(probe::ProbeError::new("timeout", None)));
                    let elapsed_ms = timing.elapsed_ms();
                    let elapsed = timing
                        .elapsed()
                        .unwrap_or_else(|| attempt_started.elapsed());
                    drop(permit);
                    if let Err(error) = &result {
                        log::warn!(
                            "[Model Probe] RequestId={} Attempt={} Error={} HTTP={:?} ElapsedMs={}",
                            log_id,
                            index + 1,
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
                                (index + 1) as u64,
                                elapsed,
                            )
                            .await;
                    }
                    (index, challenge.expected_count, result, elapsed_ms)
                });
            }
            progress.current_request = next;
            if !on_progress(progress.clone()) {
                return;
            }
            if in_flight.is_empty() {
                break;
            }
            let result = tokio::select! {
                biased;
                _ = cancelled.changed() => { progress.phase = "cancelled"; break; }
                result = in_flight.next() => result,
            };
            let Some((index, expected_count, result, elapsed)) = result else {
                break;
            };
            progress.attempted_requests += 1;
            match result {
                Ok(response)
                    if parsed_count(&response.text)
                        >= (80usize).max((expected_count as usize * 55).div_ceil(100)) =>
                {
                    let elapsed = response.metrics.elapsed_ms;
                    progress.samples.push(ProbeSample::reply(
                        index + 1,
                        response.status,
                        response.metrics,
                        None,
                    ));
                    progress.outputs.push(FingerprintOutput {
                        text: response.text,
                        expected_count,
                    });
                    progress.completed_requests = progress.outputs.len();
                    progress.total_latency_ms += elapsed;
                    progress.request_latencies_ms.push(elapsed);
                    progress.http_status = Some(response.status);
                }
                other => {
                    let (code, http_status) = match other {
                        Ok(response) => {
                            progress.samples.push(ProbeSample::reply(
                                index + 1,
                                response.status,
                                response.metrics,
                                Some("insufficient_numbers"),
                            ));
                            ("insufficient_numbers", Some(response.status))
                        }
                        Err(error) => {
                            progress.samples.push(ProbeSample::failure(
                                index + 1,
                                error.http_status,
                                error.code,
                                elapsed,
                            ));
                            (error.code, error.http_status)
                        }
                    };
                    progress.attempt_errors.push(AttemptError {
                        attempt: index + 1,
                        code,
                        http_status,
                    });
                }
            }
            if progress.outputs.len() >= TARGET {
                break;
            }
        }
        // Dropping FuturesUnordered cancels both active requests and queued permits.
        drop(in_flight);
        if progress.phase != "cancelled" {
            if progress.outputs.len() == TARGET {
                progress.phase = "completed";
            } else {
                progress.phase = "error";
                progress.error = Some("insufficient_samples");
                progress.http_status = progress
                    .attempt_errors
                    .last()
                    .and_then(|error| error.http_status);
            }
        }
        on_progress(progress);
    });
    Ok(id)
}
