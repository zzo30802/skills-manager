// @vitest-environment jsdom
import { StrictMode, act, useEffect } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { FetchReport, LibraryRepoStatus, RepoSourceUpdates } from "../lib/tauri";
import { useRepoStatus } from "./useRepoStatus";

const api = vi.hoisted(() => ({
  listLibraryRepoStatus: vi.fn(),
  listSourceUpdates: vi.fn(),
  fetchLibraryRepos: vi.fn(),
  rescanLibraryRepos: vi.fn(),
}));
const events = vi.hoisted(() => new Map<string, Set<() => void>>());

const toast = vi.hoisted(() => ({ success: vi.fn() }));

vi.mock("../lib/tauri", () => api);
vi.mock("sonner", () => ({ toast }));
vi.mock("../i18n", () => ({
  default: { t: (key: string, values?: Record<string, unknown>) => `${key}${JSON.stringify(values)}` },
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((name: string, handler: () => void) => {
    const handlers = events.get(name) ?? new Set();
    events.set(name, handlers.add(handler));
    return Promise.resolve(() => handlers.delete(handler));
  }),
}));

const unchanged = { repos: 1, added: 0, converted: 0, updated: 0, missing: 0, repo_missing: 0, restored: 0, cleared: 0 };
const status = (rel_path: string) => ({ rel_path }) as LibraryRepoStatus;

const onRecordsChanged = vi.fn();
let refresh: () => Promise<void>;
let container: HTMLDivElement;
let root: Root;

function Probe() {
  const { repoStatuses, sourceUpdates, refreshRepoStatus } = useRepoStatus(onRecordsChanged);
  useEffect(() => {
    refresh = refreshRepoStatus;
  }, [refreshRepoStatus]);
  return (
    <>
      <p>{repoStatuses.map((s) => s.rel_path).join(",")}</p>
      <i>{sourceUpdates.map((s) => s.repo).join(",")}</i>
    </>
  );
}

const render = () =>
  act(async () =>
    root.render(
      <StrictMode>
        <Probe />
      </StrictMode>
    )
  );
const focus = () => act(async () => events.get("tauri://focus")!.forEach((handler) => handler()));

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((r) => (resolve = r));
  return { promise, resolve };
}

beforeEach(() => {
  vi.resetAllMocks();
  events.clear();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.spyOn(console, "error").mockImplementation(() => {});
  api.listLibraryRepoStatus.mockResolvedValue([]);
  api.listSourceUpdates.mockResolvedValue([]);
  api.fetchLibraryRepos.mockResolvedValue({ tried: false, updated: [] });
  api.rescanLibraryRepos.mockResolvedValue(unchanged);
  onRecordsChanged.mockResolvedValue(undefined);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("useRepoStatus", () => {
  it("shows the status at launch before one forced fetch is done, then what it found", async () => {
    const fetch = deferred<FetchReport>();
    api.fetchLibraryRepos.mockReturnValue(fetch.promise);
    api.listLibraryRepoStatus.mockResolvedValueOnce([status("before")]).mockResolvedValue([status("after")]);
    await render();
    expect(container.textContent).toBe("before");
    expect(api.fetchLibraryRepos.mock.calls).toEqual([[true]]);
    await act(async () => fetch.resolve({ tried: true, updated: [] }));
    expect(container.textContent).toBe("after");
  });

  it("scans, then reads the status and fetches only what is due, on window focus", async () => {
    await render();
    vi.clearAllMocks();
    api.listLibraryRepoStatus.mockResolvedValue([status("now")]);
    await focus();
    expect(api.rescanLibraryRepos).toHaveBeenCalledTimes(1);
    expect(container.textContent).toBe("now");
    expect(api.fetchLibraryRepos.mock.calls).toEqual([[false]]);
    expect(api.rescanLibraryRepos.mock.invocationCallOrder[0]).toBeLessThan(
      api.listLibraryRepoStatus.mock.invocationCallOrder[0]
    );
    // Nothing was due, so there is nothing new to read.
    expect(api.listLibraryRepoStatus).toHaveBeenCalledTimes(1);
  });

  it("reads the status again when a fetch on focus tried something", async () => {
    await render();
    vi.clearAllMocks();
    api.fetchLibraryRepos.mockResolvedValue({ tried: true, updated: [] });
    await focus();
    expect(api.listLibraryRepoStatus).toHaveBeenCalledTimes(2);
  });

  it.each(["added", "converted", "updated", "missing", "repo_missing", "restored", "cleared"])(
    "reloads the skills when the scan on focus reports %s",
    async (field) => {
      await render();
      await focus();
      expect(onRecordsChanged).not.toHaveBeenCalled();
      api.rescanLibraryRepos.mockResolvedValue({ ...unchanged, [field]: 1 });
      await focus();
      expect(onRecordsChanged).toHaveBeenCalledTimes(1);
    }
  );

  it("still reads and fetches when the scan on focus fails", async () => {
    await render();
    vi.clearAllMocks();
    api.rescanLibraryRepos.mockRejectedValue(new Error("locked"));
    await focus();
    expect(api.listLibraryRepoStatus).toHaveBeenCalled();
    expect(api.fetchLibraryRepos).toHaveBeenCalledWith(false);
    await focus();
    expect(api.rescanLibraryRepos).toHaveBeenCalledTimes(2);
  });

  it("says which clones a fetch updated and reloads the skills", async () => {
    await render();
    vi.clearAllMocks();
    api.fetchLibraryRepos.mockResolvedValue({ tried: true, updated: ["Tools", "ios"] });
    await focus();
    expect(toast.success).toHaveBeenCalledWith('gitRepos.autoUpdated{"repos":"Tools, ios"}');
    expect(onRecordsChanged).toHaveBeenCalledTimes(1);
    expect(api.listLibraryRepoStatus).toHaveBeenCalledTimes(2);
  });

  it("says nothing when a fetch updated nothing", async () => {
    await render();
    vi.clearAllMocks();
    api.fetchLibraryRepos.mockResolvedValue({ tried: true, updated: [] });
    await focus();
    expect(toast.success).not.toHaveBeenCalled();
    expect(onRecordsChanged).not.toHaveBeenCalled();
  });

  it("does not scan twice at once", async () => {
    await render();
    const scan = deferred<typeof unchanged>();
    api.rescanLibraryRepos.mockReturnValue(scan.promise);
    await focus();
    await focus();
    expect(api.rescanLibraryRepos).toHaveBeenCalledTimes(1);
    await act(async () => scan.resolve(unchanged));
  });

  it("does not fetch again while a background fetch runs, and does after it", async () => {
    const fetch = deferred<FetchReport>();
    api.fetchLibraryRepos.mockReturnValue(fetch.promise);
    await render();
    await focus();
    expect(api.fetchLibraryRepos).toHaveBeenCalledTimes(1);
    await act(async () => fetch.resolve({ tried: false, updated: [] }));
    await focus();
    expect(api.fetchLibraryRepos).toHaveBeenCalledTimes(2);
  });

  it("fetches again after a failed fetch", async () => {
    api.fetchLibraryRepos.mockRejectedValueOnce(new Error("db"));
    await render();
    await focus();
    expect(api.fetchLibraryRepos).toHaveBeenCalledTimes(2);
  });

  it("only reads the status on refreshRepoStatus: a refresh that fetched could feed itself", async () => {
    await render();
    vi.clearAllMocks();
    await act(() => refresh());
    expect(api.listLibraryRepoStatus).toHaveBeenCalledTimes(1);
    expect(api.fetchLibraryRepos).not.toHaveBeenCalled();
    expect(api.rescanLibraryRepos).not.toHaveBeenCalled();
  });

  it("keeps the newest status when reads finish out of order", async () => {
    await render();
    const slow = deferred<LibraryRepoStatus[]>();
    api.listLibraryRepoStatus.mockReturnValueOnce(slow.promise).mockResolvedValueOnce([status("new")]);
    await act(async () => {
      const first = refresh();
      await refresh();
      slow.resolve([status("old")]);
      await first;
    });
    expect(container.textContent).toBe("new");
  });

  it("reads the authors' updates with the status, and keeps the last ones when that read fails", async () => {
    const updates = (repo: string) => [{ repo, error: null, authors: [] }] as RepoSourceUpdates[];
    api.listLibraryRepoStatus.mockResolvedValue([status("ios")]);
    api.listSourceUpdates.mockResolvedValue(updates("mine"));
    await render();
    expect(container.querySelector("i")?.textContent).toBe("mine");

    api.listLibraryRepoStatus.mockResolvedValue([status("ios"), status("android")]);
    api.listSourceUpdates.mockRejectedValue(new Error("locked"));
    await act(() => refresh());
    expect(container.querySelector("p")?.textContent).toBe("ios,android");
    expect(container.querySelector("i")?.textContent).toBe("mine");
  });

  it("stops listening when unmounted", async () => {
    await render();
    expect(events.get("tauri://focus")!.size).toBe(1);
    await act(async () => root.unmount());
    expect(events.get("tauri://focus")!.size).toBe(0);
    root = createRoot(container);
  });
});
