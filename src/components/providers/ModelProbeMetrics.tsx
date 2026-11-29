import { useTranslation } from "react-i18next";
import type {
  ModelProbeMetrics as Metrics,
  ModelProbeSample,
} from "@/types/proxy";

function quantile(values: number[], fraction: number): number | null {
  if (!values.length) return null;
  const sorted = [...values].sort((a, b) => a - b);
  const index = (sorted.length - 1) * fraction;
  const lower = Math.floor(index);
  const upper = Math.ceil(index);
  return sorted[lower] + (sorted[upper] - sorted[lower]) * (index - lower);
}

export function ModelProbeMetrics({
  samples,
  expanded = false,
}: {
  samples: ModelProbeSample[];
  expanded?: boolean;
}) {
  const { t } = useTranslation();
  if (!samples.length) return null;
  const successful = samples.filter(
    (sample) => sample.success && sample.metrics,
  );
  const values = (key: keyof Metrics) =>
    successful
      .map((sample) => sample.metrics?.[key])
      .filter(
        (value): value is number =>
          typeof value === "number" && Number.isFinite(value) && value >= 0,
      );
  const ms = (value: number | null | undefined) =>
    value == null ? "—" : `${(value / 1000).toFixed(2)} s`;
  const rate = (value: number | null | undefined) =>
    value == null ? "—" : `${value.toFixed(1)} tok/s`;
  const elapsed = values("elapsedMs");
  const generations = values("generationTokensPerSecond");
  const cacheKnown = successful.filter(
    (sample) => sample.metrics?.cacheReadTokens != null,
  );
  const cacheHits = cacheKnown.filter(
    (sample) => (sample.metrics?.cacheReadTokens ?? 0) > 0,
  ).length;
  const errorLabel = (code: string) =>
    t(`modelPerformance.errors.${code}`, {
      defaultValue: t(`modelFingerprint.errors.${code}`, {
        defaultValue: t(`modelLatencyProbe.errors.${code}`, {
          defaultValue: t(`modelKeepAlive.errors.${code}`, {
            defaultValue: t("modelLatencyProbe.failed"),
          }),
        }),
      }),
    });
  return (
    <div className="mt-2 space-y-1 text-xs tabular-nums text-fg-2">
      <p>
        {t("modelPerformance.metrics.firstText")}:{" "}
        {ms(quantile(values("firstTextMs"), 0.5))}
        {" · "}
        {t("modelPerformance.metrics.complete")}: {ms(quantile(elapsed, 0.5))}
      </p>
      <p>
        {t("modelPerformance.metrics.generation")}:{" "}
        {rate(quantile(generations, 0.5))}
        {" · "}
        {t("modelPerformance.metrics.throughput")}:{" "}
        {rate(quantile(values("endToEndTokensPerSecond"), 0.5))}
      </p>
      {!generations.length && values("charactersPerSecond").length > 0 && (
        <p>
          {t("modelPerformance.metrics.characters")}:{" "}
          {quantile(values("charactersPerSecond"), 0.5)?.toFixed(1)}{" "}
          {t("modelPerformance.charactersUnit")}
        </p>
      )}
      <p>
        {t("modelPerformance.metrics.success")}: {successful.length}/
        {samples.length}
        {` (${((successful.length / samples.length) * 100).toFixed(0)}%)`}
        {" · "}
        {elapsed.length >= 20
          ? t("modelPerformance.metrics.p95")
          : t("modelPerformance.metrics.slowest")}
        : {ms(quantile(elapsed, elapsed.length >= 20 ? 0.95 : 1))}
      </p>
      {cacheKnown.length > 0 && (
        <p>
          {t("modelPerformance.cacheHits", {
            hits: cacheHits,
            count: cacheKnown.length,
          })}
        </p>
      )}
      <details open={expanded || undefined} className="pt-1">
        <summary className="cursor-pointer text-fg-1">
          {t("modelPerformance.measurementDetails")}
        </summary>
        <p className="mt-2 max-w-2xl whitespace-normal leading-relaxed">
          {t("modelPerformance.metricHint")}
        </p>
        <p className="mt-1 max-w-2xl whitespace-normal leading-relaxed">
          {t("modelPerformance.cacheSessionHint")}
        </p>
        <div className="mt-2 overflow-x-auto rounded border border-border">
          <table className="w-full whitespace-nowrap text-left text-xs">
            <thead className="bg-muted">
              <tr>
                {[
                  "attempt",
                  "status",
                  "firstText",
                  "complete",
                  "generation",
                  "output",
                  "cache",
                ].map((key) => (
                  <th key={key} className="px-2 py-1 font-medium">
                    {t(`modelPerformance.columns.${key}`)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {[...samples]
                .sort((a, b) => a.attempt - b.attempt)
                .map((sample) => (
                  <tr key={sample.attempt} className="border-t border-border">
                    <td className="px-2 py-1">{sample.attempt}</td>
                    <td
                      className={`max-w-48 whitespace-normal px-2 py-1 ${sample.success ? "text-fg-1" : "text-destructive"}`}
                    >
                      {sample.success
                        ? t("modelPerformance.successful")
                        : errorLabel(sample.error ?? "request_failed")}
                      {sample.httpStatus != null && (
                        <span className="ml-1 text-fg-2">
                          ({sample.httpStatus})
                        </span>
                      )}
                    </td>
                    <td className="px-2 py-1">
                      {ms(sample.metrics?.firstTextMs)}
                    </td>
                    <td className="px-2 py-1">{ms(sample.elapsedMs)}</td>
                    <td className="px-2 py-1">
                      {rate(sample.metrics?.generationTokensPerSecond)}
                    </td>
                    <td className="px-2 py-1">
                      {sample.metrics?.outputTokens ?? "—"}
                    </td>
                    <td className="px-2 py-1">
                      {sample.metrics?.cacheReadTokens ?? "—"}
                    </td>
                  </tr>
                ))}
            </tbody>
          </table>
        </div>
      </details>
    </div>
  );
}
