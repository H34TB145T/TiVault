import { describe, expect, it } from "vitest";
import { browserUploadRequiredSpace, UPLOAD_SAFETY_RESERVE } from "./uploadSpace";

describe("browser upload disk budget", () => {
  it("includes the full staging copy but only one chunk for a large file", () => {
    expect(browserUploadRequiredSpace([43_000_000_000])).toBe(44_000_000_000 + UPLOAD_SAFETY_RESERVE);
  });
  it("bounds concurrent temporary chunks at four and includes existing reservations", () => {
    expect(browserUploadRequiredSpace(Array(6).fill(2_000_000_000), 123)).toBe(16_000_000_000 + 123 + UPLOAD_SAFETY_RESERVE);
  });
  it("includes small-file encryption overhead", () => {
    expect(browserUploadRequiredSpace([100])).toBe(100 + 152 + UPLOAD_SAFETY_RESERVE);
  });
});
