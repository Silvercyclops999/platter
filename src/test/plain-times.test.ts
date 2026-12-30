/** Lengths and dates as a listener reads them in a narrow row. */
import { describe, expect, it } from "vitest";
import { formatLongDuration } from "../lib/format";
import { addedShort } from "../lib/relativeTime";

const at = (y: number, m: number, d: number) => new Date(y, m, d, 12).getTime() / 1000;

describe("long lengths", () => {
  it("a whole number of hours leaves the minutes out", () => {
    expect(formatLongDuration(3 * 3_600_000)).toBe("3 hr");
    expect(formatLongDuration(3 * 3_600_000 + 9 * 60_000)).toBe("3 hr 9 min");
    expect(formatLongDuration(3 * 3_600_000 + 20_000)).toBe("3 hr");
    expect(formatLongDuration(36 * 60_000)).toBe("36 min");
  });
});

describe("a date added in a narrow row", () => {
  const now = at(2026, 11, 30);
  it("leaves this year out, and keeps any other year", () => {
    expect(addedShort(at(2026, 6, 29), now)).not.toMatch(/2026/);
    expect(addedShort(at(2026, 6, 29), now)).toMatch(/29/);
    expect(addedShort(at(2025, 6, 29), now)).toMatch(/2025/);
  });
  it("is relative within the week and empty when unknown", () => {
    expect(addedShort(now - 2 * 86_400, now)).toBe("2 days ago");
    expect(addedShort(null, now)).toBe("");
  });
});
