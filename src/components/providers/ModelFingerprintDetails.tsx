import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { settingsApi } from "@/lib/api/settings";
import provenance from "@/lib/modelTrace/vendor/provenance.json";
import license from "@/lib/modelTrace/vendor/LICENSE.txt?raw";
import type { ModelTraceResult } from "@/lib/modelTrace/types";
import type { ModelLatencyProbeProgress } from "@/types/proxy";
import { ModelProbeMetrics } from "./ModelProbeMetrics";

export function ModelFingerprintDetails({
  result,
  progress,
  model,
  providerName,
  onClose,
}: {
  result: ModelTraceResult;
  progress: Omit<ModelLatencyProbeProgress, "phase">;
  model: string;
  providerName: string;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const percent = (value: number) => `${(value * 100).toFixed(2)}%`;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent zIndex="nested" className="max-w-3xl">
        <DialogHeader>
          <DialogTitle>{t("modelFingerprint.details")}</DialogTitle>
          <DialogDescription>
            {providerName} · {model}
          </DialogDescription>
        </DialogHeader>
        <div className="min-h-0 flex-auto space-y-4 overflow-y-auto px-6 pb-4">
          <div className="rounded-lg border border-border p-3">
            <p className="text-lg font-semibold">
              {result.decision === "accept"
                ? result.accepted_model_name
                : t("modelFingerprint.rejected")}
            </p>
            <p className="mt-1 text-sm text-fg-2">
              {t("modelFingerprint.validSamples", {
                count: result.used_outputs,
              })}{" "}
              ·{" "}
              {t("modelFingerprint.unknownProbability", {
                probability: percent(result.unknown_probability),
              })}
            </p>
            <p className="mt-2 text-sm font-medium tabular-nums">
              {progress.completedRequests > 0
                ? t("modelFingerprint.totalLatency", {
                    time: `${(progress.totalLatencyMs / 1000).toFixed(2)} s`,
                    count: progress.completedRequests,
                  })
                : t("modelFingerprint.noLatency")}
            </p>
            <p className="mt-1 text-xs text-fg-2">
              {t("modelFingerprint.latencyHint")}
            </p>
            {progress.requestLatenciesMs.map((ms, index) => (
              <p key={index} className="mt-1 text-xs tabular-nums text-fg-2">
                {t("modelLatencyProbe.sample", {
                  number: index + 1,
                  time: `${(ms / 1000).toFixed(2)} s`,
                })}
              </p>
            ))}
            <ModelProbeMetrics samples={progress.samples} expanded />
          </div>
          <p className="text-sm text-fg-2">
            {t("modelFingerprint.resultHint")}
          </p>
          <div className="overflow-x-auto rounded-lg border border-border">
            <table className="w-full text-left text-sm tabular-nums">
              <thead className="bg-muted text-fg-2">
                <tr>
                  <th className="px-3 py-2">
                    {t("modelFingerprint.candidate")}
                  </th>
                  <th className="px-3 py-2">{t("modelFingerprint.family")}</th>
                  <th className="px-3 py-2">
                    {t("modelFingerprint.probability")}
                  </th>
                  <th className="px-3 py-2">
                    {t("modelFingerprint.similarity")}
                  </th>
                </tr>
              </thead>
              <tbody>
                <tr className="border-t border-border bg-muted/40">
                  <td className="px-3 py-2">{t("modelFingerprint.unknown")}</td>
                  <td className="px-3 py-2">—</td>
                  <td className="px-3 py-2 font-semibold">
                    {percent(result.unknown_probability)}
                  </td>
                  <td className="px-3 py-2">—</td>
                </tr>
                {result.results.map((candidate) => (
                  <tr key={candidate.model} className="border-t border-border">
                    <td className="px-3 py-2">{candidate.display_name}</td>
                    <td className="px-3 py-2">{candidate.family_name}</td>
                    <td className="px-3 py-2">
                      {percent(candidate.probability)}
                    </td>
                    <td className="px-3 py-2">
                      {percent(candidate.profile_similarity)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          {result.diagnostics.map((item, index) => (
            <p key={index} className="text-xs text-fg-2">
              {t("modelFingerprint.diagnostic", {
                number: index + 1,
                parsed: item.parsed_numbers,
                minimum: item.minimum_numbers,
              })}
            </p>
          ))}
          {(progress.attemptErrors?.length ?? 0) > 0 && (
            <div className="space-y-1 rounded-lg border border-border p-3 text-xs">
              {progress.attemptErrors?.map((error) => (
                <p key={error.attempt}>
                  {t("modelFingerprint.attemptError", {
                    attempt: error.attempt,
                    error: t(`modelFingerprint.errors.${error.code}`, {
                      defaultValue: t(`modelKeepAlive.errors.${error.code}`, {
                        defaultValue: t("modelLatencyProbe.failed"),
                      }),
                    }),
                  })}
                  {error.httpStatus ? ` (HTTP ${error.httpStatus})` : ""}
                </p>
              ))}
            </div>
          )}
          <details className="text-sm">
            <summary className="cursor-pointer">
              {t("modelFingerprint.rawReplies")}
            </summary>
            <div className="mt-2 space-y-2">
              {progress.outputs?.map((output, index) => (
                <pre
                  key={index}
                  className="max-h-48 overflow-auto whitespace-pre-wrap break-words rounded-md bg-muted p-3 text-xs"
                >
                  {output.text}
                </pre>
              ))}
            </div>
          </details>
          <details className="text-xs text-fg-2">
            <summary className="cursor-pointer">
              {t("modelFingerprint.about")}
            </summary>
            <Button
              variant="link"
              size="sm"
              type="button"
              onClick={() =>
                void settingsApi.openExternal(provenance.sourceUrl)
              }
            >
              ModelTrace · {provenance.sourceCommit.slice(0, 7)}
            </Button>
            <p>
              {t("modelFingerprint.bankModels", {
                count: provenance.models.length,
              })}
            </p>
            <p className="my-2 break-words">{provenance.models.join(" · ")}</p>
            <pre className="whitespace-pre-wrap">{license}</pre>
          </details>
        </div>
        <DialogFooter>
          <Button type="button" variant="outline" onClick={onClose}>
            {t("common.close")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
