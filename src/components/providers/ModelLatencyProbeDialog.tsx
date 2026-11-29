import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  Download,
  Fingerprint,
  Loader2,
  Plus,
  Square,
  Timer,
  Trash2,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { HoverTip } from "@/components/ui/hover-tip";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  MAX_CONCURRENT_MODEL_PROBES,
  useModelLatencyBatch,
  type ModelProbeMode,
} from "@/hooks/useModelLatencyBatch";
import provenance from "@/lib/modelTrace/vendor/provenance.json";
import { ModelFingerprintDetails } from "./ModelFingerprintDetails";
import { ModelProbeMetrics } from "./ModelProbeMetrics";
import { modelKeepAliveConfig } from "@/lib/modelKeepAlive";
import { cn } from "@/lib/utils";
import { proxyApi } from "@/lib/api/proxy";
import { extractCodexModelName } from "@/utils/codexConfigUtils";
import {
  claudeStackModelsFromEnv,
  normalizeClaudeStackModels,
} from "./forms/ClaudeStackModelsField";
import type { ModelKeepAliveConfig, Provider } from "@/types";

interface ModelOption {
  model: string;
  displayName?: string;
  keepAlive?: ModelKeepAliveConfig;
}
interface Selection extends ModelOption {
  key: string;
  providerId: string;
}
interface Props {
  appType: "claude" | "codex";
  providers: Record<string, Provider>;
  onClose: () => void;
  initialMode?: ModelProbeMode;
  initialModels?: Array<ModelOption & { providerId: string }>;
}

function providerModels(
  app: Props["appType"],
  provider: Provider,
): ModelOption[] {
  if (app === "claude") {
    return provider.meta?.stackModels !== undefined
      ? normalizeClaudeStackModels(provider.meta.stackModels)
      : claudeStackModelsFromEnv(provider.settingsConfig.env);
  }
  const raw = provider.settingsConfig.modelCatalog?.models;
  const models: ModelOption[] = Array.isArray(raw)
    ? raw.filter(
        (entry): entry is ModelOption =>
          typeof entry?.model === "string" && entry.model.trim() !== "",
      )
    : [];
  if (models.length > 0) return models;
  const fallback =
    typeof provider.settingsConfig.config === "string"
      ? extractCodexModelName(provider.settingsConfig.config)
      : "";
  return fallback ? [{ model: fallback }] : [];
}

const selectionKey = (providerId: string, model: string) =>
  JSON.stringify([providerId, model.trim()]);

export function ModelLatencyProbeDialog({
  appType,
  providers,
  onClose,
  initialMode = "fingerprint",
  initialModels = [],
}: Props) {
  const { t } = useTranslation();
  const providerList = useMemo(
    () =>
      Object.values(providers).sort(
        (a, b) =>
          (a.sortIndex ?? 0) - (b.sortIndex ?? 0) ||
          a.name.localeCompare(b.name),
      ),
    [providers],
  );
  const [pickedProvider, setPickedProvider] = useState(
    providerList[0]?.id ?? "",
  );
  const [manualModel, setManualModel] = useState("");
  const [search, setSearch] = useState("");
  const [selected, setSelected] = useState<Selection[]>(() =>
    initialModels.map((entry) => ({
      ...entry,
      key: selectionKey(entry.providerId, entry.model),
    })),
  );
  const [mode, setMode] = useState<ModelProbeMode>(initialMode);
  const [performanceRequests, setPerformanceRequests] = useState(5);
  const [performanceConcurrency, setPerformanceConcurrency] = useState(1);
  const [detailKey, setDetailKey] = useState<string | null>(null);
  const [remoteModels, setRemoteModels] = useState<
    Record<string, ModelOption[]>
  >({});
  const [fetchingModels, setFetchingModels] = useState(false);
  const [modelFetchError, setModelFetchError] = useState<string | null>(null);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const batch = useModelLatencyBatch();
  const provider = providers[pickedProvider];
  const catalogKey = `${appType}:${pickedProvider}`;
  const models = useMemo(() => {
    if (!provider) return [];
    const merged = new Map(
      providerModels(appType, provider).map((entry) => [entry.model, entry]),
    );
    for (const entry of remoteModels[catalogKey] ?? []) {
      if (!merged.has(entry.model)) merged.set(entry.model, entry);
    }
    return [...merged.values()];
  }, [appType, provider, remoteModels, catalogKey]);
  const visibleModels = models.filter((option) =>
    `${option.model} ${option.displayName ?? ""}`
      .toLowerCase()
      .includes(search.toLowerCase()),
  );
  const validSelected = selected.filter((entry) => providers[entry.providerId]);
  const completedModels = validSelected.filter(
    (entry) => batch.results[entry.key]?.phase === "completed",
  ).length;
  const detailEntry = validSelected.find((entry) => entry.key === detailKey);
  const detailProgress = detailKey ? batch.results[detailKey] : undefined;

  const fetchModels = async () => {
    if (!provider || batch.running || fetchingModels) return;
    const key = catalogKey;
    setFetchingModels(true);
    setModelFetchError(null);
    try {
      const fetched = await proxyApi.fetchModelProbeModels(appType, provider);
      if (!mounted.current) return;
      const unique = [
        ...new Set(fetched.map((entry) => entry.id.trim()).filter(Boolean)),
      ];
      setRemoteModels((previous) => ({
        ...previous,
        [key]: unique.map((model) => ({ model })),
      }));
    } catch (error) {
      if (!mounted.current) return;
      const code = typeof error === "string" ? error : "model_fetch_failed";
      setModelFetchError(
        t(`modelLatencyProbe.errors.${code}`, {
          defaultValue: t(`modelKeepAlive.errors.${code}`, {
            defaultValue: t("modelLatencyBatch.fetchFailed"),
          }),
        }),
      );
    } finally {
      if (mounted.current) setFetchingModels(false);
    }
  };

  const addModels = (options: ModelOption[]) => {
    if (!provider || batch.running) return;
    setSelected((previous) => {
      const existing = new Set(previous.map((entry) => entry.key));
      const additions: Selection[] = [];
      for (const option of options) {
        const model = option.model.trim();
        const key = selectionKey(provider.id, model);
        if (!model || existing.has(key)) continue;
        existing.add(key);
        additions.push({ ...option, model, key, providerId: provider.id });
      }
      return [...previous, ...additions];
    });
  };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent className="max-w-5xl">
        <DialogHeader>
          <DialogTitle>{t("modelLatencyBatch.title")}</DialogTitle>
          <DialogDescription>
            {t(
              mode === "fingerprint"
                ? "modelFingerprint.description"
                : "modelPerformance.description",
              {
                concurrency:
                  mode === "fingerprint"
                    ? MAX_CONCURRENT_MODEL_PROBES
                    : performanceConcurrency,
                count: performanceRequests,
              },
            )}
          </DialogDescription>
        </DialogHeader>
        <div className="min-h-0 flex-auto space-y-4 overflow-y-auto px-6 pb-4">
          <div className="flex flex-wrap items-center gap-3">
            <Select
              value={mode}
              disabled={batch.running}
              onValueChange={(value) => {
                batch.reset();
                setDetailKey(null);
                setMode(value as ModelProbeMode);
              }}
            >
              <SelectTrigger
                className="w-44"
                aria-label={t("modelFingerprint.mode")}
              >
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="fingerprint">
                  {t("modelFingerprint.label")}
                </SelectItem>
                <SelectItem value="performance">
                  {t("modelPerformance.label")}
                </SelectItem>
              </SelectContent>
            </Select>
            {mode === "fingerprint" && (
              <span className="text-xs text-fg-2">
                ModelTrace ·{" "}
                {t("modelFingerprint.bankModels", {
                  count: provenance.models.length,
                })}
              </span>
            )}
            {mode === "performance" && (
              <>
                <label className="flex items-center gap-2 text-sm">
                  {t("modelPerformance.requestCount")}
                  <Select
                    value={String(performanceRequests)}
                    disabled={batch.running}
                    onValueChange={(value) => {
                      batch.reset();
                      setPerformanceRequests(Number(value));
                    }}
                  >
                    <SelectTrigger
                      className="w-20"
                      aria-label={t("modelPerformance.requestCount")}
                    >
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      {[5, 10, 20].map((count) => (
                        <SelectItem key={count} value={String(count)}>
                          {count}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                </label>
                <label className="flex items-center gap-2 text-sm">
                  {t("modelPerformance.concurrency")}
                  <Select
                    value={String(performanceConcurrency)}
                    disabled={batch.running}
                    onValueChange={(value) => {
                      batch.reset();
                      setPerformanceConcurrency(Number(value));
                    }}
                  >
                    <SelectTrigger
                      className="w-20"
                      aria-label={t("modelPerformance.concurrency")}
                    >
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      {[1, 3, 5, 10].map((count) => (
                        <SelectItem key={count} value={String(count)}>
                          {count}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                </label>
              </>
            )}
          </div>
          {mode === "performance" && (
            <p className="text-xs text-fg-2">
              {t("modelPerformance.comparisonHint")}
            </p>
          )}
          <div className="space-y-3 rounded-lg border border-border p-3">
            <div className="grid gap-2 sm:grid-cols-2">
              <Select
                value={pickedProvider}
                onValueChange={(value) => {
                  setPickedProvider(value);
                  setSearch("");
                  setManualModel("");
                  setModelFetchError(null);
                }}
                disabled={batch.running || fetchingModels}
              >
                <SelectTrigger aria-label={t("modelLatencyBatch.provider")}>
                  <SelectValue placeholder={t("modelLatencyBatch.provider")} />
                </SelectTrigger>
                <SelectContent>
                  {providerList.map((entry) => (
                    <SelectItem key={entry.id} value={entry.id}>
                      {entry.name}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              <Input
                value={search}
                onChange={(event) => setSearch(event.target.value)}
                placeholder={t("modelLatencyBatch.search")}
                aria-label={t("modelLatencyBatch.search")}
              />
            </div>
            <div className="flex flex-wrap items-center gap-2">
              <Button
                type="button"
                variant="outline"
                size="sm"
                disabled={!provider || batch.running || fetchingModels}
                onClick={() => void fetchModels()}
              >
                {fetchingModels ? (
                  <Loader2 className="mr-1 h-4 w-4 animate-spin" />
                ) : (
                  <Download className="mr-1 h-4 w-4" />
                )}
                {t(
                  fetchingModels
                    ? "modelLatencyBatch.fetchingModels"
                    : "modelLatencyBatch.fetchModels",
                )}
              </Button>
              <span className="text-xs text-fg-2">
                {remoteModels[catalogKey]
                  ? t("modelLatencyBatch.fetchedModels", {
                      count: remoteModels[catalogKey].length,
                    })
                  : t("modelLatencyBatch.fetchModelsHint")}
              </span>
            </div>
            {modelFetchError && (
              <p role="alert" className="text-xs text-destructive">
                {modelFetchError}
              </p>
            )}
            <div className="flex items-center justify-between gap-2 text-xs text-fg-2">
              <span>{t("modelLatencyBatch.chooseModels")}</span>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                disabled={batch.running || visibleModels.length === 0}
                onClick={() => addModels(visibleModels)}
              >
                {t("modelLatencyBatch.addAll")}
              </Button>
            </div>
            <div className="max-h-40 overflow-y-auto rounded-md bg-surface/50">
              {visibleModels.map((option) => {
                const key = selectionKey(pickedProvider, option.model);
                return (
                  <label
                    key={key}
                    className="flex cursor-pointer items-center gap-2 rounded px-2 py-1.5 hover:bg-muted"
                  >
                    <Checkbox
                      disabled={batch.running}
                      checked={selected.some((entry) => entry.key === key)}
                      onCheckedChange={(checked) => {
                        if (checked) addModels([option]);
                        else
                          setSelected((previous) =>
                            previous.filter((entry) => entry.key !== key),
                          );
                      }}
                    />
                    <span
                      className="min-w-0 truncate text-sm"
                      title={option.model}
                    >
                      {option.displayName || option.model}
                      {option.displayName && option.displayName !== option.model
                        ? ` · ${option.model}`
                        : ""}
                    </span>
                  </label>
                );
              })}
              {visibleModels.length === 0 && (
                <p className="px-2 py-3 text-sm text-fg-2">
                  {t("modelLatencyBatch.noModels")}
                </p>
              )}
            </div>
            <div className="flex gap-2">
              <Input
                value={manualModel}
                disabled={batch.running || !provider}
                onChange={(event) => setManualModel(event.target.value)}
                placeholder={t("modelLatencyBatch.manualModel")}
                aria-label={t("modelLatencyBatch.manualModel")}
                onKeyDown={(event) => {
                  if (event.key === "Enter" && !event.nativeEvent.isComposing) {
                    event.preventDefault();
                    addModels([{ model: manualModel }]);
                    setManualModel("");
                  }
                }}
              />
              <Button
                type="button"
                variant="outline"
                disabled={batch.running || !provider || !manualModel.trim()}
                onClick={() => {
                  addModels([{ model: manualModel }]);
                  setManualModel("");
                }}
              >
                <Plus className="mr-1 h-4 w-4" />
                {t("modelLatencyBatch.add")}
              </Button>
            </div>
          </div>
          <div className="flex items-center justify-between text-sm">
            <span>
              {t("modelLatencyBatch.selected", {
                count: validSelected.length,
                completed: completedModels,
              })}
            </span>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              disabled={batch.running || validSelected.length === 0}
              onClick={() => setSelected([])}
            >
              {t("modelLatencyBatch.clear")}
            </Button>
          </div>
          {validSelected.length === 0 ? (
            <p className="py-4 text-center text-sm text-fg-2">
              {t("modelLatencyBatch.empty")}
            </p>
          ) : (
            <div className="overflow-x-auto rounded-lg border border-border">
              <table className="w-full text-left text-sm">
                <thead className="bg-muted text-fg-2">
                  <tr>
                    <th className="px-3 py-2">
                      {t("modelLatencyBatch.provider")}
                    </th>
                    <th className="px-3 py-2">
                      {t("modelLatencyBatch.model")}
                    </th>
                    <th className="px-3 py-2">
                      {t("modelLatencyBatch.result")}
                    </th>
                    <th className="w-10">
                      <span className="sr-only">
                        {t("modelLatencyBatch.actions")}
                      </span>
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {validSelected.map((entry) => {
                    const result = batch.results[entry.key];
                    const time = `${((result?.totalLatencyMs ?? 0) / 1000).toFixed(2)} s`;
                    const fingerprintLatency =
                      result && result.completedRequests > 0
                        ? t("modelFingerprint.totalLatency", {
                            time,
                            count: result.completedRequests,
                          })
                        : t(
                            result?.phase === "running"
                              ? "modelFingerprint.latencyPending"
                              : "modelFingerprint.noLatency",
                          );
                    const lastAttemptError =
                      mode === "fingerprint"
                        ? result?.attemptErrors?.at(-1)
                        : undefined;
                    const busy =
                      result?.phase === "running" || result?.phase === "queued";
                    const summary =
                      mode === "fingerprint" &&
                      result &&
                      result.phase !== "queued"
                        ? t(
                            result.phase === "running" &&
                              result.completedRequests >= 3
                              ? "modelFingerprint.analyzing"
                              : `modelFingerprint.phases.${result.phase}`,
                            {
                              completed: result.completedRequests,
                              attempts: result.attemptedRequests ?? 0,
                            },
                          )
                        : !result
                          ? t("modelLatencyBatch.ready")
                          : result.phase === "queued"
                            ? t("modelLatencyBatch.queued")
                            : result.phase === "running"
                              ? t("modelPerformance.phases.running", {
                                  current: result.currentRequest,
                                  total: result.totalRequests,
                                })
                              : t(`modelPerformance.phases.${result.phase}`, {
                                  completed: result.completedRequests,
                                  attempted: result.samples.length,
                                  total: result.totalRequests,
                                });
                    const error = result?.error
                      ? t(`modelPerformance.errors.${result.error}`, {
                          defaultValue: t(
                            `modelFingerprint.errors.${result.error}`,
                            {
                              defaultValue: t(
                                `modelLatencyProbe.errors.${result.error}`,
                                {
                                  defaultValue: t(
                                    `modelKeepAlive.errors.${result.error}`,
                                    {
                                      defaultValue: t(
                                        "modelLatencyProbe.failed",
                                      ),
                                    },
                                  ),
                                },
                              ),
                            },
                          ),
                        })
                      : "";
                    return (
                      <tr
                        key={entry.key}
                        className="border-t border-border align-top"
                      >
                        <td className="max-w-40 break-words px-3 py-2">
                          {providers[entry.providerId].name}
                        </td>
                        <td className="max-w-xs break-all px-3 py-2">
                          {entry.model}
                        </td>
                        <td
                          className={cn(
                            "px-3 py-2 tabular-nums",
                            result?.phase === "error" && "text-destructive",
                          )}
                          role="status"
                        >
                          <HoverTip
                            content={
                              <div className="space-y-1">
                                {result?.requestLatenciesMs.map((ms, index) => (
                                  <p key={index}>
                                    {t("modelLatencyProbe.sample", {
                                      number: index + 1,
                                      time: `${(ms / 1000).toFixed(2)} s`,
                                    })}
                                  </p>
                                ))}
                                {mode === "fingerprint" && result && (
                                  <>
                                    <p>{fingerprintLatency}</p>
                                    <p>{t("modelFingerprint.latencyHint")}</p>
                                  </>
                                )}
                                {error && (
                                  <>
                                    <p>
                                      {error}
                                      {result?.httpStatus
                                        ? ` (HTTP ${result.httpStatus})`
                                        : ""}
                                    </p>
                                    <p>
                                      {t("modelLatencyProbe.diagnosticHint")}
                                    </p>
                                  </>
                                )}
                                {!result?.requestLatenciesMs.length &&
                                  !error && <p>{summary}</p>}
                              </div>
                            }
                          >
                            <span tabIndex={0}>{summary}</span>
                          </HoverTip>
                          {mode === "fingerprint" &&
                            result &&
                            result.phase !== "queued" && (
                              <p className="mt-1 text-xs font-medium text-fg-2">
                                {fingerprintLatency}
                              </p>
                            )}
                          {mode === "fingerprint" && result?.fingerprint && (
                            <div className="mt-1 space-y-1">
                              <p className="text-sm font-medium text-fg-1">
                                {result.fingerprint.decision === "accept"
                                  ? `${result.fingerprint.accepted_model_name} · ${(result.fingerprint.probability * 100).toFixed(2)}%`
                                  : t("modelFingerprint.rejected")}
                              </p>
                              <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                onClick={() => setDetailKey(entry.key)}
                              >
                                {t("modelFingerprint.details")}
                              </Button>
                            </div>
                          )}
                          {mode === "performance" &&
                            (result?.completedRequests ?? 0) > 0 && (
                              <p className="text-xs text-fg-2">
                                {t("modelLatencyProbe.partial", { time })}
                              </p>
                            )}
                          {result && (
                            <ModelProbeMetrics samples={result.samples} />
                          )}
                          {error && (
                            <p className="text-xs">
                              {error}
                              {result?.httpStatus
                                ? ` (HTTP ${result.httpStatus})`
                                : ""}
                            </p>
                          )}
                          {lastAttemptError && result?.phase === "error" && (
                            <p className="mt-1 text-xs">
                              {t("modelFingerprint.attemptError", {
                                attempt: lastAttemptError.attempt,
                                error: t(
                                  `modelFingerprint.errors.${lastAttemptError.code}`,
                                  {
                                    defaultValue: t(
                                      `modelKeepAlive.errors.${lastAttemptError.code}`,
                                      {
                                        defaultValue: t(
                                          "modelLatencyProbe.failed",
                                        ),
                                      },
                                    ),
                                  },
                                ),
                              })}
                              {lastAttemptError.httpStatus
                                ? ` (HTTP ${lastAttemptError.httpStatus})`
                                : ""}
                            </p>
                          )}
                        </td>
                        <td className="p-1">
                          <HoverTip
                            content={t(
                              busy
                                ? "modelLatencyProbe.cancel"
                                : "common.delete",
                            )}
                          >
                            <Button
                              type="button"
                              variant="ghost"
                              size="icon"
                              disabled={batch.running && !busy}
                              aria-label={t(
                                busy
                                  ? "modelLatencyProbe.cancel"
                                  : "common.delete",
                              )}
                              onClick={() =>
                                busy
                                  ? batch.cancelOne(entry.key)
                                  : setSelected((previous) =>
                                      previous.filter(
                                        (value) => value.key !== entry.key,
                                      ),
                                    )
                              }
                            >
                              {busy ? (
                                <Square className="h-3.5 w-3.5" />
                              ) : (
                                <Trash2 className="h-4 w-4" />
                              )}
                            </Button>
                          </HoverTip>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          )}
          {batch.cancelFailed && (
            <p className="text-sm text-destructive">
              {t("modelLatencyProbe.cancelFailed")}
            </p>
          )}
        </div>
        <DialogFooter>
          <Button type="button" variant="outline" onClick={onClose}>
            {t("common.close")}
          </Button>
          {batch.running ? (
            <Button
              type="button"
              variant="destructive"
              disabled={batch.cancelling}
              onClick={batch.cancelAll}
            >
              <Square className="mr-1 h-4 w-4" />
              {t(
                batch.cancelling
                  ? "modelLatencyProbe.cancelling"
                  : "modelLatencyBatch.cancelAll",
              )}
            </Button>
          ) : (
            <Button
              type="button"
              disabled={validSelected.length === 0}
              onClick={() =>
                batch.start(
                  validSelected.map((entry) => ({
                    key: entry.key,
                    appType,
                    provider: providers[entry.providerId],
                    model: entry.model,
                    timeoutSeconds: modelKeepAliveConfig(entry.keepAlive)
                      .timeoutSeconds,
                  })),
                  mode,
                  {
                    requestCount: performanceRequests,
                    concurrency: performanceConcurrency,
                  },
                )
              }
            >
              {mode === "fingerprint" ? (
                <Fingerprint className="mr-1 h-4 w-4" />
              ) : (
                <Timer className="mr-1 h-4 w-4" />
              )}
              {t(
                mode === "fingerprint"
                  ? "modelFingerprint.start"
                  : "modelPerformance.start",
              )}
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
      {detailEntry && detailProgress?.fingerprint && (
        <ModelFingerprintDetails
          result={detailProgress.fingerprint}
          progress={detailProgress}
          model={detailEntry.model}
          providerName={providers[detailEntry.providerId].name}
          onClose={() => setDetailKey(null)}
        />
      )}
    </Dialog>
  );
}
