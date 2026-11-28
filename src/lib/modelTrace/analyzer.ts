import type { ModelTraceOutput, ModelTraceResult } from "./types";

/** One shared worker per probe panel keeps the inference engine off the UI thread. */
export class ModelTraceAnalyzer {
  private worker: Worker | null = null;
  private nextId = 0;
  private pending = new Map<
    number,
    {
      resolve: (result: ModelTraceResult) => void;
      reject: (error: Error) => void;
    }
  >();

  async analyze(outputs: ModelTraceOutput[]): Promise<ModelTraceResult> {
    if (!this.worker) {
      this.worker = new Worker(new URL("./worker.ts", import.meta.url), {
        type: "module",
      });
      this.worker.onmessage = ({
        data,
      }: MessageEvent<{
        id: number;
        result?: ModelTraceResult;
        error?: string;
      }>) => {
        const pending = this.pending.get(data.id);
        if (!pending) return;
        this.pending.delete(data.id);
        if (data.result) pending.resolve(data.result);
        else
          pending.reject(
            new Error(data.error ?? "fingerprint_analysis_failed"),
          );
      };
      this.worker.onerror = () => this.dispose("fingerprint_analysis_failed");
    }
    const id = ++this.nextId;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.worker!.postMessage({ id, outputs });
    });
  }

  dispose(code = "cancelled") {
    this.worker?.terminate();
    this.worker = null;
    for (const pending of this.pending.values())
      pending.reject(new Error(code));
    this.pending.clear();
  }
}
