import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Loader2, Square, Timer } from "lucide-react";
import { Button } from "@/components/ui/button";
import { HoverTip } from "@/components/ui/hover-tip";
import { proxyApi } from "@/lib/api/proxy";
import { cn } from "@/lib/utils";
import type { Provider } from "@/types";
import type { ModelLatencyProbeProgress } from "@/types/proxy";

interface Props {
  appType: "claude" | "codex";
  providerId?: string;
  model: string;
  timeoutSeconds: number;
  getProvider?: () => Provider;
}

interface ActiveProbe {
  batchId?: string;
  cancelRequested: boolean;
  finished: boolean;
}

const initialProgress = (): ModelLatencyProbeProgress => ({
  phase: "running",
  currentRequest: 1,
  completedRequests: 0,
  totalRequests: 5,
  totalLatencyMs: 0,
  requestLatenciesMs: [],
  error: null,
  httpStatus: null,
});

export function ModelLatencyProbeButton({
  appType,
  providerId,
  model,
  timeoutSeconds,
  getProvider,
}: Props) {
  const { t } = useTranslation();
  const active = useRef<ActiveProbe | null>(null);
  const [progress, setProgress] = useState<ModelLatencyProbeProgress | null>(
    null,
  );
  const [cancelling, setCancelling] = useState(false);
  const [cancelFailed, setCancelFailed] = useState(false);

  useEffect(() => {
    setProgress(null);
    setCancelling(false);
    setCancelFailed(false);
    return () => {
      const probe = active.current;
      active.current = null;
      if (probe && !probe.finished) {
        probe.cancelRequested = true;
        if (probe.batchId) {
          void proxyApi.cancelModelLatencyProbe(probe.batchId).catch(() => {});
        }
      }
    };
  }, [appType, providerId, model]);

  const start = async () => {
    if (active.current || !getProvider || !model.trim()) return;
    const probe: ActiveProbe = { cancelRequested: false, finished: false };
    active.current = probe;
    setProgress(initialProgress());
    setCancelling(false);
    setCancelFailed(false);
    try {
      const batchId = await proxyApi.startModelLatencyProbe(
        appType,
        getProvider(),
        model.trim(),
        timeoutSeconds,
        (next) => {
          if (active.current !== probe) return;
          setProgress(next);
          if (next.phase !== "running") {
            probe.finished = true;
            active.current = null;
            setCancelling(false);
          }
        },
      );
      probe.batchId = batchId;
      // Cancel may be clicked (or the row removed) before IPC returns its id.
      if (probe.cancelRequested && !probe.finished) {
        try {
          await proxyApi.cancelModelLatencyProbe(batchId);
        } catch {
          if (active.current === probe) {
            probe.cancelRequested = false;
            setCancelling(false);
            setCancelFailed(true);
          }
        }
      }
    } catch (error) {
      if (active.current !== probe) return;
      probe.finished = true;
      active.current = null;
      setCancelling(false);
      setProgress({
        ...initialProgress(),
        phase: "error",
        error: error instanceof Error ? error.message : String(error),
      });
    }
  };

  const cancel = async () => {
    const probe = active.current;
    if (!probe || probe.cancelRequested) return;
    probe.cancelRequested = true;
    setCancelling(true);
    setCancelFailed(false);
    if (!probe.batchId) return;
    try {
      await proxyApi.cancelModelLatencyProbe(probe.batchId);
    } catch {
      if (active.current !== probe) return;
      probe.cancelRequested = false;
      setCancelling(false);
      setCancelFailed(true);
    }
  };

  const running = progress?.phase === "running";
  const elapsed = `${((progress?.totalLatencyMs ?? 0) / 1000).toFixed(2)} s`;
  const errorMessage = progress?.error
    ? t(`modelLatencyProbe.errors.${progress.error}`, {
        defaultValue: t(`modelKeepAlive.errors.${progress.error}`, {
          defaultValue: t("modelLatencyProbe.failed"),
        }),
      })
    : "";
  const summary = !progress
    ? ""
    : running
      ? t("modelLatencyProbe.running", { current: progress.currentRequest })
      : progress.phase === "completed"
        ? t("modelLatencyProbe.total", { time: elapsed })
        : t(
            `modelLatencyProbe.${progress.phase}${progress.completedRequests === 0 ? "WithoutSamples" : ""}`,
            {
              completed: progress.completedRequests,
              time: elapsed,
            },
          );
  const detail = (
    <div className="max-w-sm space-y-1 text-xs">
      <p>{t("modelLatencyProbe.hint")}</p>
      {progress && <p>{summary}</p>}
      {progress?.requestLatenciesMs.map((ms, index) => (
        <p key={index}>
          {t("modelLatencyProbe.sample", {
            number: index + 1,
            time: `${(ms / 1000).toFixed(2)} s`,
          })}
        </p>
      ))}
      {errorMessage && (
        <>
          <p>
            {errorMessage}
            {progress?.httpStatus ? ` (HTTP ${progress.httpStatus})` : ""}
          </p>
          <p>{t("modelLatencyProbe.diagnosticHint")}</p>
        </>
      )}
      {cancelFailed && <p>{t("modelLatencyProbe.cancelFailed")}</p>}
    </div>
  );

  return (
    <div className="flex min-w-0 flex-1 flex-col items-stretch gap-1">
      <HoverTip
        content={!model.trim() ? t("modelLatencyProbe.enterModel") : detail}
      >
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="h-9 gap-1.5 px-2"
          disabled={cancelling || (!running && (!getProvider || !model.trim()))}
          onClick={() => void (running ? cancel() : start())}
          aria-label={`${model} ${t(running ? "modelLatencyProbe.cancel" : "modelLatencyProbe.label")}`}
        >
          {cancelling ? (
            <Loader2 className="h-3.5 w-3.5 animate-spin" />
          ) : running ? (
            <Square className="h-3.5 w-3.5" />
          ) : (
            <Timer className="h-3.5 w-3.5" />
          )}
          {t(
            cancelling
              ? "modelLatencyProbe.cancelling"
              : running
                ? "modelLatencyProbe.cancel"
                : "modelLatencyProbe.label",
          )}
        </Button>
      </HoverTip>
      {progress && (
        <HoverTip content={detail}>
          <span
            role="status"
            tabIndex={0}
            className={cn(
              "text-center text-xs tabular-nums",
              progress.phase === "error" ? "text-destructive" : "text-fg-2",
            )}
          >
            {summary}
            {running && progress.completedRequests > 0 && (
              <span className="block">
                {t("modelLatencyProbe.partial", { time: elapsed })}
              </span>
            )}
            {progress.phase === "error" && (
              <span className="block">
                {errorMessage}
                {progress.httpStatus && (
                  <span className="block">HTTP {progress.httpStatus}</span>
                )}
              </span>
            )}
            {cancelFailed && (
              <span className="block text-destructive">
                {t("modelLatencyProbe.cancelFailed")}
              </span>
            )}
          </span>
        </HoverTip>
      )}
    </div>
  );
}
