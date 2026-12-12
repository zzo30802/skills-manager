// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MyAccountsSetting } from "./MyAccountsSetting";

const api = vi.hoisted(() => ({ getSettings: vi.fn(), setSettings: vi.fn() }));
const app = vi.hoisted(() => ({ refreshRepoStatus: vi.fn() }));
const toast = vi.hoisted(() => ({ success: vi.fn(), error: vi.fn() }));

vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key }) }));
vi.mock("sonner", () => ({ toast }));
vi.mock("../context/AppContext", () => ({ useApp: () => app }));
vi.mock("../lib/tauri", () => api);

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.clearAllMocks();
  app.refreshRepoStatus.mockResolvedValue(undefined);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

async function render() {
  await act(async () => root.render(<MyAccountsSetting />));
}

const input = () => container.querySelector("input")!;

async function type(value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  await act(async () => {
    setter.call(input(), value);
    input().dispatchEvent(new Event("input", { bubbles: true }));
  });
}

async function save() {
  await act(async () => container.querySelector("button")!.click());
}

describe("MyAccountsSetting", () => {
  it("shows the saved accounts, saves new ones and refreshes the repo labels", async () => {
    api.getSettings.mockResolvedValue("zzo30802");
    api.setSettings.mockResolvedValue(undefined);
    await render();
    expect(api.getSettings).toHaveBeenCalledWith("my_git_accounts");
    expect(input().value).toBe("zzo30802");

    await type("  zzo30802, my-org ");
    await save();
    expect(api.setSettings).toHaveBeenCalledWith("my_git_accounts", "zzo30802, my-org");
    expect(toast.success).toHaveBeenCalledWith("settings.myAccounts.saved");
    expect(app.refreshRepoStatus).toHaveBeenCalledTimes(1);
  });

  it("says when saving failed and does not claim success", async () => {
    api.getSettings.mockResolvedValue(null);
    api.setSettings.mockRejectedValue(new Error("disk full"));
    await render();
    expect(input().value).toBe("");

    await type("me");
    await save();
    expect(toast.error).toHaveBeenCalledTimes(1);
    expect(toast.success).not.toHaveBeenCalled();
    expect(app.refreshRepoStatus).not.toHaveBeenCalled();
  });
});
