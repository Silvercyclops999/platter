import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { backend } from "../lib/backend";
import { idVariants, plainId, serverTagOf } from "../lib/ids";
import type { MockBackend } from "../lib/mock";
import { DEFAULT_SETTINGS } from "../lib/types";
import { SettingsPage } from "../pages/SettingsPage";
import { ServerSwitcher } from "../shell/ServerSwitcher";
import { useApp } from "../stores/app";
import { useSettings } from "../stores/settings";

const mock = backend as MockBackend;
const ZED = "mock-friend-03/7";
const ZED_TAG = "9c0d1e2f";

beforeEach(async () => {
  mock.librariesMock.oneServer = false;
  await mock.settingsSet({ libraries: [], serverView: "all" });
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS } });
  useApp.setState({ auth: { state: "signedIn", username: "listener", needsServerPick: false } });
});

async function librariesRow() {
  render(<SettingsPage />);
  const row = await waitFor(() => {
    const r = document.querySelector('[data-setting="servers"]');
    expect(r).toBeTruthy();
    return r as HTMLElement;
  });
  const list = await within(row).findByRole("list", { name: "Music servers" });
  await within(list).findByRole("switch", { name: "Include Music on Basement Server" });
  return { list };
}

describe("Settings, servers and libraries", () => {
  it("lists owned and shared servers with their libraries, the main one always in", async () => {
    const { list } = await librariesRow();
    const servers = within(list).getAllByRole("listitem").filter((li) => li.classList.contains("library-source"));
    expect(servers.map((s) => s.querySelector(".library-source__name")?.textContent)).toEqual(["Basement Server", "Cabin NAS", "Zed's Plex"]);
    expect(servers[0]).toHaveTextContent("Yours, on your network");
    expect(servers[1]).toHaveTextContent("Yours, offline");
    expect(servers[2]).toHaveTextContent("Shared with you, through the Plex relay");
    const main = within(list).getByRole("switch", { name: "Include Music on Basement Server" });
    expect(main).toBeChecked();
    expect(main).toBeDisabled();
    expect(within(list).getByRole("switch", { name: "Include Archive on Basement Server" })).not.toBeChecked();
  });

  it("includes a shared library and leaves it out again, kept for this device", async () => {
    const user = userEvent.setup();
    const { list } = await librariesRow();
    const zed = within(list).getByRole("switch", { name: "Include Zed's music on Zed's Plex" });
    await user.click(zed);
    expect(zed).toBeChecked();
    await waitFor(async () => expect((await mock.settingsGet()).libraries).toEqual([ZED]));
    await user.click(zed);
    await waitFor(async () => expect((await mock.settingsGet()).libraries).toEqual([]));
    expect(zed).not.toBeChecked();
  });
});

describe("Settings, a Plex server the account can't see any more", () => {
  it("keeps its own row and never shows another server's libraries as its own", async () => {
    const saved = await mock.serversSaved();
    const plex = saved.find((x) => x.kind === "plex")!;
    vi.spyOn(backend, "serversSaved").mockResolvedValue([...saved, { ...plex, tag: "0badcafe", name: "Old Tower", primary: false }]);
    try {
      const { list } = await librariesRow();
      expect(within(list).getAllByRole("switch", { name: "Include Music on Basement Server" })).toHaveLength(1);
      const old = within(list).getAllByRole("listitem").find((li) => li.getAttribute("data-server") === "0badcafe")!;
      expect(old).toHaveTextContent("Old Tower");
      expect(within(old).queryByRole("switch")).toBeNull();
    } finally {
      vi.restoreAllMocks();
    }
  });
});

describe("The sidebar server switcher", () => {
  it("isn't there with only one server", async () => {
    render(<ServerSwitcher />);
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.queryByRole("combobox", { name: "Show music from" })).toBeNull();
  });

  it("shows All servers and each server, and switching shows one server's music", async () => {
    await mock.settingsSet({ libraries: [ZED] });
    useSettings.setState({ settings: { ...DEFAULT_SETTINGS, libraries: [ZED] } });
    const user = userEvent.setup();
    render(<ServerSwitcher />);
    const select = await screen.findByRole("combobox", { name: "Show music from" });
    expect(within(select).getAllByRole("option").map((o) => o.textContent)).toEqual(["All servers", "Basement Server", "Zed's Plex"]);
    expect(select).toHaveValue("all");
    await user.selectOptions(select, "Zed's Plex");
    await waitFor(async () => expect((await mock.settingsGet()).serverView).toBe(ZED_TAG));
    expect(select).toHaveValue(ZED_TAG);
  });
});

describe("Item ids with their server", () => {
  it("reads the server tag and keeps ids saved before tags matching", () => {
    expect(plainId("0a1b2c3d:123")).toBe("123");
    expect(serverTagOf("0a1b2c3d:123")).toBe("0a1b2c3d");
    expect(serverTagOf("local:abc")).toBeNull();
    expect(idVariants("0a1b2c3d:123")).toEqual(["0a1b2c3d:123", "123"]);
    expect(idVariants("daily:1")).toEqual(["daily:1"]);
  });
});
