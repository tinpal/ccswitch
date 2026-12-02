import type { ModelKeepAliveConfig } from "@/types";
import { retryDelayConfig, validRetryDelay } from "@/lib/retryDelay";

export const DEFAULT_MODEL_KEEP_ALIVE: ModelKeepAliveConfig = {
  enabled: false,
  useMinimalPrompt: true,
  sessionHeaderMode: "strip_keep_alive",
  intervalSeconds: 60,
  retryIntervalSeconds: 5,
  retryDelay: retryDelayConfig(),
  timeoutSeconds: 120,
  recoveryConcurrency: 2,
};

export function modelKeepAliveConfig(
  value?: Partial<ModelKeepAliveConfig>,
): ModelKeepAliveConfig {
  return {
    ...DEFAULT_MODEL_KEEP_ALIVE,
    ...value,
    useMinimalPrompt: value?.useMinimalPrompt ?? true,
    sessionHeaderMode: value?.sessionHeaderMode ?? "strip_keep_alive",
    retryDelay: retryDelayConfig(value?.retryDelay),
  };
}

export function validModelKeepAlive(value?: ModelKeepAliveConfig): boolean {
  if (!value) return true;
  const config = modelKeepAliveConfig(value);
  return (
    typeof config.enabled === "boolean" &&
    typeof config.useMinimalPrompt === "boolean" &&
    ["preserve", "strip_keep_alive", "reuse_keep_alive", "strip_all"].includes(
      config.sessionHeaderMode ?? "",
    ) &&
    validRetryDelay(config.retryDelay) &&
    Number.isInteger(config.intervalSeconds) &&
    config.intervalSeconds >= 1 &&
    config.intervalSeconds <= 86400 &&
    Number.isInteger(config.retryIntervalSeconds) &&
    config.retryIntervalSeconds >= 0 &&
    config.retryIntervalSeconds <= 86400 &&
    Number.isInteger(config.timeoutSeconds) &&
    config.timeoutSeconds >= 1 &&
    config.timeoutSeconds <= 3600 &&
    Number.isInteger(config.recoveryConcurrency) &&
    config.recoveryConcurrency >= 1 &&
    config.recoveryConcurrency <= 64
  );
}
