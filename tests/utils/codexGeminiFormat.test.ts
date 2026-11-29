import { describe, expect, it } from "vitest";
import { codexApiFormatFromWireApi } from "@/utils/codexConfigUtils";
import { providerNeedsRouting } from "@/utils/providerCapabilities";

describe("Codex Gemini Native upstream", () => {
  it("recognizes the saved wire format", () => {
    expect(codexApiFormatFromWireApi("gemini_native")).toBe("gemini_native");
  });

  it("requires local conversion for Gemini", () => {
    expect(
      providerNeedsRouting("codex", {
        id: "gemini",
        name: "Gemini",
        settingsConfig: {},
        meta: { apiFormat: "gemini_native" },
      }),
    ).toBe(true);
  });
});
