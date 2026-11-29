import { lazy, Suspense, useState } from "react";
import { useTranslation } from "react-i18next";
import { ScanLine } from "lucide-react";
import { Button } from "@/components/ui/button";
import { toast } from "@/lib/toast";
import type { ModelKeepAliveConfig, Provider } from "@/types";

const ProbeDialog = lazy(() =>
  import("../ModelLatencyProbeDialog").then((module) => ({
    default: module.ModelLatencyProbeDialog,
  })),
);

export function ModelProbeButton({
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
      <Button
        type="button"
        variant="outline"
        size="sm"
        className="h-9 shrink-0 gap-1"
        disabled={!getProvider || !model.trim()}
        aria-label={`${model} ${t("modelLatencyBatch.title")}`}
        onClick={() => {
          try {
            if (getProvider) setProvider(getProvider());
          } catch {
            toast.error(t("modelKeepAlive.errors.configuration_error"));
          }
        }}
      >
        <ScanLine className="h-4 w-4" />
        {t("modelLatencyBatch.title")}
      </Button>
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
