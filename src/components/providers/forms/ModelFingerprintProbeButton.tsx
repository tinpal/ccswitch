import { lazy, Suspense, useState } from "react";
import { useTranslation } from "react-i18next";
import { Fingerprint } from "lucide-react";
import { Button } from "@/components/ui/button";
import { HoverTip } from "@/components/ui/hover-tip";
import { toast } from "@/lib/toast";
import type { ModelKeepAliveConfig, Provider } from "@/types";

const ProbeDialog = lazy(() =>
  import("../ModelLatencyProbeDialog").then((module) => ({
    default: module.ModelLatencyProbeDialog,
  })),
);

export function ModelFingerprintProbeButton({
  appType,
  model,
  keepAlive,
  getProvider,
}: {
  appType: "claude" | "codex";
  model: string;
  keepAlive?: ModelKeepAliveConfig;
  getProvider?: () => Provider;
}) {
  const { t } = useTranslation();
  const [provider, setProvider] = useState<Provider | null>(null);
  return (
    <>
      <HoverTip content={t("modelFingerprint.label")}>
        <Button
          type="button"
          variant="ghost"
          size="icon"
          className="h-9 w-9 shrink-0"
          disabled={!getProvider || !model.trim()}
          aria-label={`${model} ${t("modelFingerprint.label")}`}
          onClick={() => {
            try {
              if (getProvider) setProvider(getProvider());
            } catch {
              toast.error(t("modelKeepAlive.errors.configuration_error"));
            }
          }}
        >
          <Fingerprint className="h-4 w-4" />
        </Button>
      </HoverTip>
      {provider && (
        <Suspense fallback={null}>
          <ProbeDialog
            appType={appType}
            providers={{ [provider.id]: provider }}
            initialMode="fingerprint"
            initialModels={[
              { providerId: provider.id, model: model.trim(), keepAlive },
            ]}
            onClose={() => setProvider(null)}
          />
        </Suspense>
      )}
    </>
  );
}
