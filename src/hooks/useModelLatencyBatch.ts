import { useEffect, useRef, useState } from "react";
import { proxyApi } from "@/lib/api/proxy";
import type { Provider } from "@/types";
import type { ModelLatencyProbeProgress } from "@/types/proxy";
import { ModelTraceAnalyzer } from "@/lib/modelTrace/analyzer";
import { generateChallenges } from "@/lib/modelTrace/vendor/challenge-browser.js";
import type { ModelTraceResult } from "@/lib/modelTrace/types";

export type ModelProbeMode = "performance" | "fingerprint";

export interface ModelLatencyTarget {
  key: string;
  appType: "claude" | "codex";
  provider: Provider;
  model: string;
  timeoutSeconds: number;
}

export type ModelLatencyBatchProgress = Omit<
  ModelLatencyProbeProgress,
  "phase"
> & {
  phase: ModelLatencyProbeProgress["phase"] | "queued";
};

interface Job {
  target: ModelLatencyTarget;
  batchId?: string;
  cancelRequested: boolean;
  finished: boolean;
  latest?: ModelLatencyProbeProgress;
  nativeFinished?: boolean;
  analyzedCount?: number;
  analysis?: Promise<void>;
  analysisError?: string;
  fingerprint?: ModelTraceResult;
  finish?: (progress: ModelLatencyBatchProgress) => void;
}

interface Run {
  queue: ModelLatencyTarget[];
  active: Map<string, Job>;
  cancelled: boolean;
  disposed: boolean;
  mode: ModelProbeMode;
  concurrency: number;
}

const initial = (
  phase: ModelLatencyBatchProgress["phase"],
  mode: ModelProbeMode = "performance",
  requestCount = 5,
): ModelLatencyBatchProgress => ({
  phase,
  currentRequest: phase === "queued" ? 0 : 1,
  completedRequests: 0,
  totalRequests: mode === "fingerprint" ? 3 : requestCount,
  totalLatencyMs: 0,
  requestLatenciesMs: [],
  samples: [],
  error: null,
  httpStatus: null,
});

export const MAX_CONCURRENT_MODEL_PROBES = 10;

/** Performance attempts are serial per model; cross-model concurrency is explicit. */
export function useModelLatencyBatch() {
  const current = useRef<Run | null>(null);
  const analyzer = useRef<ModelTraceAnalyzer | null>(null);
  const [results, setResults] = useState<
    Record<string, ModelLatencyBatchProgress>
  >({});
  const [running, setRunning] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [cancelFailed, setCancelFailed] = useState(false);

  useEffect(
    () => () => {
      const run = current.current;
      current.current = null;
      analyzer.current?.dispose();
      analyzer.current = null;
      if (!run) return;
      run.disposed = true;
      run.cancelled = true;
      run.queue = [];
      for (const job of run.active.values()) {
        job.cancelRequested = true;
        if (job.batchId)
          void proxyApi.cancelModelLatencyProbe(job.batchId).catch(() => {});
      }
    },
    [],
  );

  const requestCancel = async (run: Run, job: Job) => {
    job.cancelRequested = true;
    if (job.nativeFinished && job.latest && !job.finished) {
      job.finish?.({
        ...job.latest,
        phase: "cancelled",
        error: null,
        fingerprint: job.fingerprint,
      });
      return;
    }
    if (!job.batchId || job.finished) return;
    try {
      await proxyApi.cancelModelLatencyProbe(job.batchId);
    } catch {
      if (current.current !== run || run.disposed) return;
      job.cancelRequested = false;
      setCancelling(false);
      setCancelFailed(true);
    }
  };

  const start = (
    targets: ModelLatencyTarget[],
    mode: ModelProbeMode = "performance",
    options: { concurrency?: number; requestCount?: number } = {},
  ) => {
    if (current.current || targets.length === 0) return;
    const requestCount = [5, 10, 20].includes(options.requestCount ?? 5)
      ? (options.requestCount ?? 5)
      : 5;
    const run: Run = {
      queue: [...targets],
      active: new Map(),
      cancelled: false,
      disposed: false,
      mode,
      concurrency:
        mode === "fingerprint"
          ? MAX_CONCURRENT_MODEL_PROBES
          : Math.min(
              MAX_CONCURRENT_MODEL_PROBES,
              Math.max(1, options.concurrency ?? 1),
            ),
    };
    current.current = run;
    setResults(
      Object.fromEntries(
        targets.map((target) => [
          target.key,
          initial("queued", mode, requestCount),
        ]),
      ),
    );
    setRunning(true);
    setCancelling(false);
    setCancelFailed(false);

    const publish = (key: string, progress: ModelLatencyBatchProgress) => {
      if (current.current === run && !run.disposed) {
        setResults((previous) => ({ ...previous, [key]: progress }));
      }
    };
    const finish = (job: Job, progress: ModelLatencyBatchProgress) => {
      if (job.finished) return;
      job.finished = true;
      run.active.delete(job.target.key);
      publish(job.target.key, progress);
      pump();
    };
    const pump = () => {
      if (current.current !== run || run.disposed) return;
      while (
        !run.cancelled &&
        run.active.size < run.concurrency &&
        run.queue.length > 0
      ) {
        const target = run.queue.shift()!;
        const job: Job = { target, cancelRequested: false, finished: false };
        job.finish = (progress) => finish(job, progress);
        run.active.set(target.key, job);
        publish(target.key, initial("running", mode, requestCount));
        const onProgress = (progress: ModelLatencyProbeProgress) => {
          if (job.finished || run.disposed) return;
          if (mode === "performance") {
            if (progress.phase === "running") publish(target.key, progress);
            else finish(job, progress);
            return;
          }
          job.latest = progress;
          job.nativeFinished = progress.phase !== "running";
          if (run.cancelled || job.cancelRequested) {
            // A terminal reply can race the cancellation IPC. Do not start a
            // fresh local analysis after the user has cancelled this model.
            if (job.nativeFinished) {
              finish(job, {
                ...progress,
                phase: "cancelled",
                error: null,
                fingerprint: job.fingerprint,
              });
            } else {
              publish(target.key, {
                ...progress,
                fingerprint: job.fingerprint,
              });
            }
            return;
          }
          const count = progress.outputs?.length ?? 0;
          if (count > 0 && count !== job.analyzedCount) {
            job.analyzedCount = count;
            job.analysisError = undefined;
            analyzer.current ??= new ModelTraceAnalyzer();
            job.analysis = analyzer.current
              .analyze(progress.outputs!)
              .then((result) => {
                if (job.finished || job.analyzedCount !== count) return;
                job.fingerprint = result;
                if (job.latest?.phase === "running")
                  publish(target.key, { ...job.latest, fingerprint: result });
              })
              .catch((error: unknown) => {
                if (!job.finished && job.analyzedCount === count) {
                  job.analysisError =
                    error instanceof Error
                      ? error.message
                      : "fingerprint_analysis_failed";
                }
              });
          }
          if (!job.nativeFinished) {
            publish(target.key, { ...progress, fingerprint: job.fingerprint });
          } else if (progress.phase === "cancelled" || count === 0) {
            finish(job, { ...progress, fingerprint: job.fingerprint });
          } else {
            publish(target.key, {
              ...progress,
              phase: "running",
              fingerprint: job.fingerprint,
            });
            void (job.analysis ?? Promise.resolve()).then(() => {
              if (job.finished) return;
              finish(job, {
                ...progress,
                fingerprint: job.fingerprint,
                phase: job.analysisError ? "error" : progress.phase,
                error: job.analysisError ?? progress.error,
              });
            });
          }
        };
        const startRequest =
          mode === "fingerprint"
            ? proxyApi.startModelFingerprintProbe(
                target.appType,
                target.provider,
                target.model,
                Math.max(240, target.timeoutSeconds),
                generateChallenges(6),
                onProgress,
              )
            : proxyApi.startModelPerformanceProbe(
                target.appType,
                target.provider,
                target.model,
                Math.max(240, target.timeoutSeconds),
                requestCount,
                onProgress,
              );
        void startRequest
          .then(async (batchId) => {
            job.batchId = batchId;
            if ((run.cancelled || job.cancelRequested) && !job.finished) {
              await requestCancel(run, job);
            }
          })
          .catch((error: unknown) => {
            finish(job, {
              ...initial("error", mode),
              error: error instanceof Error ? error.message : String(error),
            });
          });
      }
      if (run.active.size === 0 && run.queue.length === 0) {
        current.current = null;
        setRunning(false);
        setCancelling(false);
      }
    };
    pump();
  };

  const cancelOne = (key: string) => {
    const run = current.current;
    if (!run) return;
    const queued = run.queue.some((target) => target.key === key);
    if (queued) {
      run.queue = run.queue.filter((target) => target.key !== key);
      setResults((previous) => ({
        ...previous,
        [key]: initial("cancelled", run.mode),
      }));
    } else {
      const job = run.active.get(key);
      if (job) void requestCancel(run, job);
    }
  };

  const cancelAll = () => {
    const run = current.current;
    if (!run) return;
    run.cancelled = true;
    setCancelling(true);
    setCancelFailed(false);
    const queued = run.queue.map((target) => target.key);
    run.queue = [];
    setResults((previous) => ({
      ...previous,
      ...Object.fromEntries(
        queued.map((key) => [key, initial("cancelled", run.mode)]),
      ),
    }));
    for (const job of run.active.values()) void requestCancel(run, job);
    if (run.mode === "fingerprint") {
      analyzer.current?.dispose();
      analyzer.current = null;
    }
    if (run.active.size === 0) {
      current.current = null;
      setRunning(false);
      setCancelling(false);
    }
  };

  return {
    results,
    running,
    cancelling,
    cancelFailed,
    start,
    cancelOne,
    cancelAll,
    reset: () => {
      if (!current.current) setResults({});
    },
  };
}
