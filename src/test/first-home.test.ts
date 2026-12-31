import { afterEach, describe, expect, it, vi } from "vitest";
import { backend } from "../lib/backend";
import { askForHome, FIRST_HOME_MS, homeData } from "../lib/firstHome";
import type { HomeData } from "../lib/types";

const answer = (n: number) => ({ n }) as unknown as HomeData;

afterEach(() => vi.restoreAllMocks());

describe("Home asked for before the page is up", () => {
  it("the first Home gets the early answer, later ones ask again", async () => {
    let n = 0;
    const home = vi.spyOn(backend, "home").mockImplementation(async () => answer(++n));
    askForHome();
    expect(home).toHaveBeenCalledTimes(1);
    expect(await homeData()).toEqual(answer(1));
    expect(home).toHaveBeenCalledTimes(1);
    expect(await homeData()).toEqual(answer(2));
  });

  it("an answer from before signing in is not used", async () => {
    let n = 0;
    vi.spyOn(backend, "home").mockImplementation(async () => answer(++n));
    const now = vi.spyOn(performance, "now").mockReturnValue(100);
    askForHome();
    now.mockReturnValue(100 + FIRST_HOME_MS + 1);
    expect(await homeData()).toEqual(answer(2));
  });

  it("an early ask that failed is asked again", async () => {
    const home = vi.spyOn(backend, "home").mockRejectedValueOnce(new Error("not ready")).mockResolvedValue(answer(7));
    askForHome();
    expect(await homeData()).toEqual(answer(7));
    expect(home).toHaveBeenCalledTimes(2);
  });
});
