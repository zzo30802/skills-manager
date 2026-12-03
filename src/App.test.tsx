// @vitest-environment jsdom
import { act, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Outlet } from "react-router-dom";
import App from "./App";

vi.mock("sonner", () => ({ Toaster: () => null }));
vi.mock("./context/AppContext", () => ({ AppProvider: ({ children }: { children: ReactNode }) => children }));
vi.mock("./context/ThemeContext", () => ({
  ThemeProvider: ({ children }: { children: ReactNode }) => children,
  useThemeContext: () => ({ resolvedTheme: "dark" }),
}));
vi.mock("./components/Layout", () => ({ Layout: () => <Outlet /> }));
vi.mock("./components/HelpDialog", () => ({ HelpDialog: () => null }));
vi.mock("./components/CloseActionGuard", () => ({ CloseActionGuard: () => null }));
vi.mock("./components/FirstRunRestoreDialog", () => ({ FirstRunRestoreDialog: () => <p>first-run</p> }));
vi.mock("./components/WhatsNewDialog", () => ({ WhatsNewOnUpdate: () => null }));
vi.mock("./views/Dashboard", () => ({ Dashboard: () => <p>dashboard</p> }));
vi.mock("./views/MySkills", () => ({ MySkills: () => null }));
vi.mock("./views/WorkspaceView", () => ({ WorkspaceView: () => null }));
vi.mock("./views/workspaceConfigs", () => ({ CODING_WORKSPACE_CONFIG: {}, LOBSTER_WORKSPACE_CONFIG: {} }));
vi.mock("./views/GitRepos", () => ({ GitRepos: () => null }));
vi.mock("./views/InstallSkills", () => ({ InstallSkills: () => null }));
vi.mock("./views/Settings", () => ({ Settings: () => null }));
vi.mock("./views/ProjectDetail", () => ({ ProjectDetail: () => null }));
vi.mock("./views/Backup", () => ({ Backup: () => <p>backup</p> }));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("App with backup hidden", () => {
  it("sends /backup to the dashboard and never offers a restore", async () => {
    window.history.pushState(null, "", "/backup");
    await act(async () => root.render(<App />));
    expect(window.location.pathname).toBe("/");
    expect(container.textContent).toBe("dashboard");
  });
});
