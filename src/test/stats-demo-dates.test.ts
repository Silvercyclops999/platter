import { describe, expect, it } from "vitest";
import { buildFixtures } from "../lib/mock/fixtures";
import { seedStatsHistory } from "../lib/mock/stats";

const monthOf = (ms: number) => {
  const d = new Date(ms);
  return `${d.getFullYear()}-${d.getMonth() + 1}`;
};

describe("the demo listening history", () => {
  const fx = buildFixtures();
  // Local times: the first seconds and minutes of a year and of a month,
  // and an ordinary day.
  const times = [
    new Date(2027, 0, 1, 0, 0, 5),
    new Date(2027, 0, 1, 0, 17),
    new Date(2027, 2, 1, 0, 2),
    new Date(2027, 1, 28, 23, 59),
    new Date(2027, 5, 15, 14, 30),
  ];

  it.each(times)("has this month and this year in it at %s", (when) => {
    const now = when.getTime();
    const plays = seedStatsHistory(fx, now);
    expect(plays.every((p) => p.at < now && p.ms > 0)).toBe(true);
    expect(plays.some((p) => monthOf(p.at) === monthOf(now))).toBe(true);
    expect(plays.some((p) => new Date(p.at).getFullYear() === when.getFullYear())).toBe(true);
    expect(plays.map((p) => p.at)).toEqual([...plays.map((p) => p.at)].sort((a, b) => a - b));
  });

  it("still has last year in it on New Year's Day", () => {
    const plays = seedStatsHistory(fx, new Date(2027, 0, 1, 0, 17).getTime());
    expect(plays.filter((p) => new Date(p.at).getFullYear() === 2026).length).toBeGreaterThan(100);
  });
});
