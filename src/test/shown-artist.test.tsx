import { renderHook } from "@testing-library/react";
import { beforeEach, describe, expect, it } from "vitest";
import { useShownArtist } from "../lib/useShownArtist";
import { useRouter, type Route } from "../stores/router";

const here = (): Route => {
  const r = useRouter.getState();
  return r.entries[r.index].route;
};

describe("an artist under two names", () => {
  beforeEach(() => useRouter.getState().reset());

  it("opens the one page they share, without a step for Back", () => {
    useRouter.getState().navigate({ name: "artist", id: "2" });
    const { rerender } = renderHook(({ shown }: { shown?: string }) => useShownArtist("2", shown), { initialProps: {} as { shown?: string } });
    expect(here()).toEqual({ name: "artist", id: "2" });
    rerender({ shown: "1" });
    expect(here()).toEqual({ name: "artist", id: "1" });
    useRouter.getState().back();
    expect(here()).toEqual({ name: "home" });
  });

  it("leaves any other page alone", () => {
    useRouter.getState().navigate({ name: "artist", id: "1" });
    renderHook(() => useShownArtist("1", "1"));
    expect(here()).toEqual({ name: "artist", id: "1" });
    useRouter.getState().navigate({ name: "search", query: "x" });
    renderHook(() => useShownArtist("2", "1"));
    expect(here()).toEqual({ name: "search", query: "x" });
  });
});
