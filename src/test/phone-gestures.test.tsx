/**
 * The phone's gestures beyond the song row swipe: long press for a menu,
 * the mini player's swipes, pulling now playing and the lyrics down from
 * anywhere, the back swipe from mid-page, dragging rows in the queue and a
 * playlist, and pull to refresh. The real touch path is checked in the
 * browser mock; these pin the rules and the failures.
 */
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { backend } from "../lib/backend";
import { usePhoneForm } from "../phone/form";
import { HELD_EVENT, HOLD_MS, holdAction, holdRef, installLongPress } from "../phone/gestures";
import { autoScrollStep, AUTO_SCROLL_MAX_PX, dragShift, evenTarget, midsTarget } from "../phone/listDrag";
import { MINI_OPEN_PX, miniRelease } from "../phone/miniSwipe";
import { edgeClaims, MID_BACK_SLANT, midBackAllowed } from "../phone/motion";
import { moved, PhonePlaylist } from "../phone/pages/Playlist";
import { phone, usePhoneUi } from "../phone/phoneUi";
import { pullClaims, pullCloses } from "../phone/pullToClose";
import { PULL_MAX_PX, PULL_REFRESH_PX, pullDistance, usePullRefresh, PullMark, pullProps } from "../phone/pullRefresh";
import { useToasts } from "../stores/toasts";

beforeEach(() => {
  act(() => {
    usePhoneForm.setState({ phone: true });
    usePhoneUi.setState({ sheets: [], nowPlaying: false, lyrics: false });
    useToasts.setState({ toasts: [] });
  });
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  act(() => usePhoneForm.setState({ phone: false }));
});

const down = (el: Element, x = 100, y = 100, id = 1) => fireEvent.pointerDown(el, { pointerId: id, clientX: x, clientY: y, button: 0, pointerType: "touch" });
const moveTo = (el: Element, x: number, y: number, id = 1) => fireEvent.pointerMove(el, { pointerId: id, clientX: x, clientY: y, pointerType: "touch" });
const up = (el: Element, x = 100, y = 100, id = 1) => fireEvent.pointerUp(el, { pointerId: id, clientX: x, clientY: y, pointerType: "touch" });

describe("long press", () => {
  function setup() {
    const root = document.createElement("div");
    root.innerHTML = `<ul><li data-hold><button class="main">Song</button><button data-hold-menu>More</button></li><li><button class="plain">Plain</button></li></ul>`;
    document.body.appendChild(root);
    const menu = vi.fn();
    const play = vi.fn();
    root.querySelector("[data-hold-menu]")!.addEventListener("click", menu);
    root.querySelector(".main")!.addEventListener("click", play);
    const stop = installLongPress(root);
    return { root, menu, play, main: root.querySelector(".main")!, stop };
  }

  it("a still press opens the row's menu, and the tap on lifting doesn't also play it", () => {
    vi.useFakeTimers();
    const { menu, play, main, stop } = setup();
    down(main);
    act(() => void vi.advanceTimersByTime(HOLD_MS + 10));
    expect(menu).toHaveBeenCalledTimes(1);
    up(main);
    fireEvent.click(main);
    expect(play).not.toHaveBeenCalled();
    // The next tap is a tap again.
    down(main);
    up(main);
    fireEvent.click(main);
    expect(play).toHaveBeenCalledTimes(1);
    stop();
  });

  it("a held press whose click never comes doesn't eat the next tap", () => {
    vi.useFakeTimers();
    const { menu, play, main, stop } = setup();
    down(main);
    act(() => void vi.advanceTimersByTime(HOLD_MS + 10));
    up(main);
    expect(menu).toHaveBeenCalledTimes(1);
    // No click after the hold (as WebKit often does): the next press starts fresh.
    fireEvent.pointerDown(document.body, { pointerId: 2, clientX: 5, clientY: 5, pointerType: "touch" });
    down(main, 100, 100, 3);
    up(main, 100, 100, 3);
    fireEvent.click(main);
    expect(play).toHaveBeenCalledTimes(1);
    stop();
  });

  it("a quick tap, or a press that moves (a scroll), opens nothing", () => {
    vi.useFakeTimers();
    const { menu, main, stop } = setup();
    down(main);
    act(() => void vi.advanceTimersByTime(HOLD_MS / 3));
    up(main);
    act(() => void vi.advanceTimersByTime(HOLD_MS));
    down(main);
    moveTo(main, 100, 130);
    act(() => void vi.advanceTimersByTime(HOLD_MS + 10));
    expect(menu).not.toHaveBeenCalled();
    stop();
  });

  it("a press on something that went away mid-press (a cover that loaded) opens no menu", () => {
    vi.useFakeTimers();
    const { root, menu, stop } = setup();
    const stand = document.createElement("span");
    root.querySelector(".main")!.appendChild(stand);
    down(stand);
    stand.remove();
    act(() => void vi.advanceTimersByTime(HOLD_MS + 10));
    expect(menu).not.toHaveBeenCalled();
    stop();
  });

  it("a menu that opens tells the swipes under the finger to let go", () => {
    vi.useFakeTimers();
    const { main, stop } = setup();
    const heard = vi.fn();
    document.addEventListener(HELD_EVENT, heard);
    down(main);
    act(() => void vi.advanceTimersByTime(HOLD_MS + 10));
    expect(heard).toHaveBeenCalledTimes(1);
    document.removeEventListener(HELD_EVENT, heard);
    stop();
  });

  it("only rows and tiles with a menu answer; handles and plain buttons don't", () => {
    const { root, stop } = setup();
    expect(holdAction(root.querySelector(".main"), root)).toBeTypeOf("function");
    expect(holdAction(root.querySelector(".plain"), root)).toBeNull();
    const tile = document.createElement("button");
    root.appendChild(tile);
    const open = vi.fn();
    holdRef(open)(tile);
    holdAction(tile, root)?.();
    expect(open).toHaveBeenCalled();
    holdRef(undefined)(tile);
    expect(holdAction(tile, root)).toBeNull();
    const handle = document.createElement("span");
    handle.className = "ph-handle";
    root.querySelector("li")!.appendChild(handle);
    expect(holdAction(handle, root)).toBeNull();
    stop();
  });
});

describe("the mini player's swipes", () => {
  const g = { dy: 0, vx: 0, vy: 0, width: 380 };
  it("sideways past a quarter (or a flick) changes the song, short of it springs back", () => {
    expect(miniRelease({ ...g, axis: "x", dx: -120 })).toBe("next");
    expect(miniRelease({ ...g, axis: "x", dx: 120 })).toBe("previous");
    expect(miniRelease({ ...g, axis: "x", dx: -40 })).toBe("snap");
    expect(miniRelease({ ...g, axis: "x", dx: -40, vx: -1 })).toBe("next");
    // A flick back the other way at the end doesn't count.
    expect(miniRelease({ ...g, axis: "x", dx: -40, vx: 1 })).toBe("snap");
  });
  it("up far enough (or flicked) opens the player; down does nothing", () => {
    expect(miniRelease({ ...g, axis: "y", dx: 0, dy: -MINI_OPEN_PX })).toBe("open");
    expect(miniRelease({ ...g, axis: "y", dx: 0, dy: -26, vy: -1 })).toBe("open");
    expect(miniRelease({ ...g, axis: "y", dx: 0, dy: -12 })).toBe("snap");
    expect(miniRelease({ ...g, axis: "y", dx: 0, dy: 200 })).toBe("snap");
  });
});

describe("pulling now playing and the lyrics down", () => {
  it("a pull is down, more than sideways, from the top of the screen", () => {
    expect(pullClaims(0, 4, 0)).toBeNull();
    expect(pullClaims(2, 20, 0)).toBe(true);
    expect(pullClaims(30, 20, 0)).toBe(false);
    expect(pullClaims(0, -20, 0)).toBe(false);
    // Scrolled down to the cards: a downward drag scrolls back up.
    expect(pullClaims(0, 20, 120)).toBe(false);
  });
  it("closes past a quarter of the screen or with a flick", () => {
    expect(pullCloses(220, 0, 844)).toBe(true);
    expect(pullCloses(100, 0, 844)).toBe(false);
    expect(pullCloses(40, 1, 844)).toBe(true);
    expect(pullCloses(10, 1, 844)).toBe(false);
  });
});

describe("the back swipe from mid-page", () => {
  it("starts anywhere but on what has its own sideways drag", () => {
    const host = document.createElement("div");
    host.innerHTML = `<div class="ph-page"><h1>Title</h1><ul><li class="ph-swipe"><button>Song</button></li></ul><div class="shelf"><button>Card</button></div><div class="ph-seek"><span>line</span></div></div>`;
    document.body.appendChild(host);
    expect(midBackAllowed(host.querySelector("h1"), host)).toBe(true);
    expect(midBackAllowed(host.querySelector(".ph-swipe button"), host)).toBe(false);
    // A row with nothing to do on a right swipe leaves it to the page.
    host.querySelector(".ph-swipe")!.classList.add("ph-swipe--no-right");
    expect(midBackAllowed(host.querySelector(".ph-swipe button"), host)).toBe(true);
    host.querySelector(".ph-swipe")!.classList.remove("ph-swipe--no-right");
    expect(midBackAllowed(host.querySelector(".ph-seek span"), host)).toBe(false);
    // A map or anything else drawn to be dragged keeps its own drags.
    const stage = document.createElement("div");
    stage.innerHTML = `<canvas role="application"></canvas>`;
    host.querySelector(".ph-page")!.appendChild(stage);
    expect(midBackAllowed(stage.querySelector("canvas"), host)).toBe(false);
    // A sideways shelf scrolled along scrolls back first; one at its start lets the swipe through.
    const shelf = host.querySelector<HTMLElement>(".shelf")!;
    Object.defineProperty(shelf, "scrollWidth", { value: 900 });
    Object.defineProperty(shelf, "clientWidth", { value: 400 });
    expect(midBackAllowed(shelf.querySelector("button"), host)).toBe(true);
    shelf.scrollLeft = 120;
    Object.defineProperty(shelf, "scrollLeft", { value: 120 });
    expect(midBackAllowed(shelf.querySelector("button"), host)).toBe(false);
    host.remove();
  });
  it("away from the edge it has to be clearly sideways", () => {
    expect(edgeClaims(30, 22)).toBe(true);
    expect(edgeClaims(30, 22, MID_BACK_SLANT)).toBe(false);
    expect(edgeClaims(40, 10, MID_BACK_SLANT)).toBe(true);
  });
});

describe("dragging rows", () => {
  it("lands by whole rows, or by where measured rows sit", () => {
    expect(evenTarget(0, 140, 5, 64)).toBe(2);
    expect(evenTarget(3, -900, 5, 64)).toBe(0);
    expect(evenTarget(1, 20, 5, 64)).toBe(1);
    // A heading between rows: the middles say where it lands.
    const mids = [32, 96, 204, 268];
    expect(midsTarget(3, 150, mids)).toBe(2);
    expect(midsTarget(0, 230, mids)).toBe(2);
  });
  it("the dragged row follows the finger and the rows it passes step aside", () => {
    const d = { from: 1, to: 3, moved: 130 };
    expect([0, 1, 2, 3, 4].map((i) => dragShift(i, d, 64))).toEqual([0, 130, -64, -64, 0]);
    const back = { from: 3, to: 1, moved: -130 };
    expect([0, 1, 2, 3, 4].map((i) => dragShift(i, back, 64))).toEqual([0, 64, 64, -130, 0]);
    expect(dragShift(2, null, 64)).toBe(0);
  });
  it("scrolls the list by itself near the top and bottom", () => {
    expect(autoScrollStep(400, 100, 800)).toBe(0);
    expect(autoScrollStep(100, 100, 800)).toBe(-AUTO_SCROLL_MAX_PX);
    expect(autoScrollStep(800, 100, 800)).toBe(AUTO_SCROLL_MAX_PX);
    expect(autoScrollStep(780, 100, 800)).toBeGreaterThan(0);
  });
  it("a move puts the row at its new place", () => {
    expect(moved(["a", "b", "c", "d"], 0, 2)).toEqual(["b", "c", "a", "d"]);
    expect(moved(["a", "b", "c", "d"], 3, 0)).toEqual(["d", "a", "b", "c"]);
  });
});

describe("reordering a playlist on the phone", () => {
  /** The page's own three dots offer Change the order; the sheet itself is drawn by the shell. */
  async function changeOrder() {
    fireEvent.click((await screen.findAllByRole("button", { name: /^More for / }, { timeout: 6000 }))[0]);
    const sheet = usePhoneUi.getState().sheets.slice(-1)[0];
    if (sheet?.kind !== "playlist" || !sheet.onReorder) throw new Error("no Change the order");
    act(() => (phone.closeSheets(), sheet.onReorder!()));
  }

  it("Change the order shows each song's handle; a drag moves it at once and tells the server where", async () => {
    const page = await backend.playlistPage("500");
    const move = vi.spyOn(backend, "playlistMove").mockResolvedValue(undefined);
    render(<PhonePlaylist id="500" />);
    await changeOrder();
    const list = screen.getByRole("list", { name: "Songs, to put in order" });
    const handle = within(list).getByRole("button", { name: `Move ${page.tracks[0].title}` });
    down(handle, 300, 100);
    moveTo(handle, 300, 230);
    up(handle, 300, 230);
    expect(move).toHaveBeenCalledWith("500", [page.itemIds[0]], page.itemIds[2]);
    const titles = within(list).getAllByRole("button", { name: /^Move / }).map((b) => b.getAttribute("aria-label"));
    expect(titles.slice(0, 3)).toEqual([`Move ${page.tracks[1].title}`, `Move ${page.tracks[2].title}`, `Move ${page.tracks[0].title}`]);
    // The songs have the page to themselves until Done; then they play on tap again, and focus is back on the menu.
    expect(screen.getByRole("button", { name: "Done" })).toHaveFocus();
    expect(screen.queryByRole("button", { name: /^Play / })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Done" }));
    expect(screen.queryByRole("list", { name: "Songs, to put in order" })).toBeNull();
    expect(screen.getByRole("button", { name: `More for ${page.playlist.title}` })).toHaveFocus();
  });

  it("a move the server refuses goes back, and says so", async () => {
    const page = await backend.playlistPage("500");
    vi.spyOn(backend, "playlistMove").mockRejectedValue({ kind: "network", message: "offline" });
    render(<PhonePlaylist id="500" />);
    await changeOrder();
    const list = screen.getByRole("list", { name: "Songs, to put in order" });
    fireEvent.keyDown(within(list).getByRole("button", { name: `Move ${page.tracks[0].title}` }), { key: "ArrowDown" });
    await waitFor(() => expect(useToasts.getState().toasts.map((t) => t.message).join(" ")).toMatch(/Couldn't move the song/));
    const first = within(screen.getByRole("list", { name: "Songs, to put in order" })).getAllByRole("button", { name: /^Move / })[0];
    expect(first).toHaveAccessibleName(`Move ${page.tracks[0].title}`);
  });
});

describe("pull to refresh", () => {
  function Page({ refresh }: { refresh: () => Promise<unknown> }) {
    const pull = usePullRefresh(refresh);
    return (
      <div ref={pull.ref} data-testid="page" className={pullProps(pull).className} style={pullProps(pull).style}>
        <PullMark {...pull} />
        <p>Home</p>
      </div>
    );
  }
  const touch = (el: Element, type: "touchStart" | "touchMove" | "touchEnd", y: number) =>
    fireEvent[type](el, { touches: type === "touchEnd" ? [] : [{ clientX: 100, clientY: y }], changedTouches: [{ clientX: 100, clientY: y }] });

  it("the page follows at half pace, up to a limit", () => {
    expect(pullDistance(100)).toBe(50);
    expect(pullDistance(-40)).toBe(0);
    expect(pullDistance(1000)).toBe(PULL_MAX_PX);
  });

  it("past the mark it refreshes, spinning until done; short of it nothing happens", async () => {
    const refresh = vi.fn().mockResolvedValue(undefined);
    render(<Page refresh={refresh} />);
    const el = screen.getByTestId("page");
    touch(el, "touchStart", 100);
    touch(el, "touchMove", 140);
    touch(el, "touchEnd", 140);
    expect(refresh).not.toHaveBeenCalled();
    touch(el, "touchStart", 100);
    touch(el, "touchMove", 120);
    touch(el, "touchMove", 100 + (PULL_REFRESH_PX + 10) * 2);
    touch(el, "touchEnd", 100 + (PULL_REFRESH_PX + 10) * 2);
    expect(refresh).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("status", { name: "Refreshing" })).toBeInTheDocument();
    await waitFor(() => expect(screen.queryByRole("status", { name: "Refreshing" })).toBeNull(), { timeout: 3000 });
  });

  it("a drag down the A to Z index never refreshes", () => {
    const refresh = vi.fn().mockResolvedValue(undefined);
    render(
      <div>
        <Page refresh={refresh} />
      </div>,
    );
    const el = screen.getByTestId("page");
    const index = document.createElement("nav");
    index.className = "ph-lib-index";
    el.appendChild(index);
    touch(index, "touchStart", 100);
    touch(index, "touchMove", 120);
    touch(index, "touchMove", 400);
    touch(index, "touchEnd", 400);
    expect(refresh).not.toHaveBeenCalled();
  });

  it("the system taking the touch mid-pull refreshes nothing, and the page goes back", () => {
    const refresh = vi.fn().mockResolvedValue(undefined);
    render(<Page refresh={refresh} />);
    const el = screen.getByTestId("page");
    touch(el, "touchStart", 100);
    touch(el, "touchMove", 120);
    touch(el, "touchMove", 400);
    fireEvent.touchCancel(el, { touches: [], changedTouches: [{ clientX: 100, clientY: 400 }] });
    expect(refresh).not.toHaveBeenCalled();
    expect(el.className).not.toContain("is-following");
  });

  it("a second finger during a pull doesn't leave the page stuck down", () => {
    const refresh = vi.fn().mockResolvedValue(undefined);
    render(<Page refresh={refresh} />);
    const el = screen.getByTestId("page");
    touch(el, "touchStart", 100);
    touch(el, "touchMove", 120);
    touch(el, "touchMove", 180);
    fireEvent.touchStart(el, { touches: [{ clientX: 100, clientY: 180 }, { clientX: 200, clientY: 300 }], changedTouches: [{ clientX: 200, clientY: 300 }] });
    fireEvent.touchEnd(el, { touches: [{ clientX: 100, clientY: 180 }], changedTouches: [{ clientX: 200, clientY: 300 }] });
    expect(el.className).toContain("is-following");
    touch(el, "touchEnd", 180);
    expect(refresh).not.toHaveBeenCalled();
    expect(el.className).not.toContain("is-following");
  });

  it("a refresh that fails still ends (the page stays as it was)", async () => {
    const refresh = vi.fn().mockRejectedValue(new Error("offline"));
    render(<Page refresh={refresh} />);
    const el = screen.getByTestId("page");
    touch(el, "touchStart", 100);
    touch(el, "touchMove", 120);
    touch(el, "touchMove", 400);
    touch(el, "touchEnd", 400);
    expect(refresh).toHaveBeenCalled();
    await waitFor(() => expect(screen.queryByRole("status", { name: "Refreshing" })).toBeNull(), { timeout: 3000 });
    expect(screen.getByText("Home")).toBeInTheDocument();
  });
});

describe("the queue's handles", () => {
  it("a song from the album dragged down stays there, in its new place", async () => {
    const { usePlayer, player } = await import("../stores/player");
    const t = (await backend.playlistPage("500")).tracks;
    const item = (track: (typeof t)[number], i: number, source: "context" | "user" = "context") => ({ itemId: `q${i}`, track, source });
    const s = {
      status: "paused" as const,
      track: t[0],
      positionMs: 0,
      durationMs: t[0].durationMs,
      volume: 0.5,
      muted: false,
      shuffle: false,
      shuffledContexts: [],
      repeat: "off" as const,
      queue: { current: item(t[0], 0), userQueue: [item(t[5], 5, "user")], nextUp: [item(t[1], 1), item(t[2], 2), item(t[3], 3)], history: [], context: { kind: "playlist" as const, id: "500", title: "List" } },
    };
    act(() => usePlayer.setState({ state: s as never, local: s as never, positionMs: 0, durationMs: s.durationMs, remote: null }));
    const move = vi.spyOn(player, "queueMove").mockResolvedValue(undefined);
    const { PhoneShell } = await import("../phone/PhoneShell");
    render(<PhoneShell />);
    act(() => phone.push({ kind: "queue" }));
    const handle = await screen.findByTestId("handle-q1");
    down(handle, 300, 100);
    moveTo(handle, 300, 230);
    up(handle, 300, 230);
    // Two rows down among the three album songs (the added song stays first).
    expect(move).toHaveBeenCalledWith("q1", 2, true);
    // An added song dragged far down stays the last added song.
    const own = screen.getByTestId("handle-q5");
    down(own, 300, 100, 4);
    moveTo(own, 300, 400, 4);
    up(own, 300, 400, 4);
    expect(move).toHaveBeenCalledTimes(1);
    // The song under the finger finishes mid-drag and the list moves up: the drag ends and nothing moves.
    const next = screen.getByTestId("handle-q2");
    down(next, 300, 100, 5);
    moveTo(next, 300, 170, 5);
    act(() => {
      const st = { ...s, queue: { ...s.queue, current: item(t[1], 1), nextUp: [item(t[2], 2), item(t[3], 3)] } };
      usePlayer.setState({ state: st as never, local: st as never });
    });
    await new Promise((r) => requestAnimationFrame(() => r(null)));
    up(next, 300, 230, 5);
    expect(move).toHaveBeenCalledTimes(1);
  });

  it("Arrow Up on the first song from the album moves it into the added songs", async () => {
    const { usePlayer, player } = await import("../stores/player");
    const t = (await backend.playlistPage("500")).tracks;
    const item = (track: (typeof t)[number], i: number, source: "context" | "user" = "context") => ({ itemId: `q${i}`, track, source });
    const s = {
      status: "paused" as const,
      track: t[0],
      positionMs: 0,
      durationMs: t[0].durationMs,
      volume: 0.5,
      muted: false,
      shuffle: false,
      shuffledContexts: [],
      repeat: "off" as const,
      queue: { current: item(t[0], 0), userQueue: [item(t[5], 5, "user")], nextUp: [item(t[1], 1), item(t[2], 2)], history: [], context: { kind: "playlist" as const, id: "500", title: "List" } },
    };
    act(() => usePlayer.setState({ state: s as never, local: s as never, positionMs: 0, durationMs: s.durationMs, remote: null }));
    const move = vi.spyOn(player, "queueMove").mockResolvedValue(undefined);
    const { PhoneShell } = await import("../phone/PhoneShell");
    render(<PhoneShell />);
    act(() => phone.push({ kind: "queue" }));
    fireEvent.keyDown(await screen.findByTestId("handle-q1"), { key: "ArrowUp" });
    expect(move).toHaveBeenCalledWith("q1", 0);
  });
});
