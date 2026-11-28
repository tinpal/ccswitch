import { analyzeGlobalOutputs } from "./vendor/fingerprint-core.js";
import bankUrl from "./vendor/unified_bank.json?url";
import type { ModelTraceOutput, ModelTraceResult } from "./types";

interface Request {
  id: number;
  outputs: ModelTraceOutput[];
}
interface Reply {
  id: number;
  result?: ModelTraceResult;
  error?: string;
}
const scope = self as unknown as {
  onmessage: ((event: MessageEvent<Request>) => void) | null;
  postMessage: (reply: Reply) => void;
};
let bank: Promise<unknown> | undefined;
scope.onmessage = async ({ data }) => {
  try {
    // This is a bundled local asset; no credentials or answers leave the app.
    bank ??= fetch(bankUrl).then((response) => {
      if (!response.ok) throw new Error("fingerprint_bank_failed");
      return response.json();
    });
    const loaded = await bank;
    scope.postMessage({
      id: data.id,
      result: analyzeGlobalOutputs(data.outputs, loaded),
    });
  } catch (error) {
    scope.postMessage({
      id: data.id,
      error:
        error instanceof Error && error.message === "fingerprint_bank_failed"
          ? error.message
          : "fingerprint_analysis_failed",
    });
  }
};
