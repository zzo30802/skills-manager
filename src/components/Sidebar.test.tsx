// @vitest-environment jsdom
import { renderToStaticMarkup } from "react-dom/server";
import { MemoryRouter } from "react-router-dom";
import { describe, expect, it, vi } from "vitest";
import { Sidebar } from "./Sidebar";
import type { LibraryRepoStatus, Project } from "../lib/tauri";

const app = vi.hoisted(() => ({
  repoStatuses: [] as Partial<LibraryRepoStatus>[],
  projects: [] as Partial<Project>[],
}));

vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key }) }));
vi.mock("../lib/tauri", () => ({ getSettings: vi.fn() }));
// Lists are empty and everything else in the context is a function.
vi.mock("../context/AppContext", () => ({
  useApp: () =>
    new Proxy({} as Record<string, unknown>, {
      get: (_, key) => {
        if (key === "repoStatuses") return app.repoStatuses;
        if (key === "projects") return app.projects;
        if (["presets", "tools", "managedSkills"].includes(String(key))) return [];
        if (["activePreset", "viewedPreset"].includes(String(key))) return null;
        return () => {};
      },
    }),
}));

describe("Sidebar", () => {
  it("has no entry for the hidden backup feature", () => {
    const html = renderToStaticMarkup(
      <MemoryRouter>
        <Sidebar />
      </MemoryRouter>
    );
    expect(html).toContain('href="/my-skills"');
    expect(html).not.toContain("/backup");
    expect(html.indexOf('href="/git-repos"')).toBeGreaterThan(html.indexOf('href="/my-skills"'));
  });

  const render = () =>
    renderToStaticMarkup(
      <MemoryRouter>
        <Sidebar />
      </MemoryRouter>
    );
  const clean = { missing: false, error: null, operation: null, conflicts: 0, uncommitted: 0, unpushed: 0, behind: 0 };

  it("counts the Git repos needing something done, and shows nothing when none does", () => {
    app.repoStatuses = [clean, { ...clean, uncommitted: 2, unpushed: 1 }, { ...clean, missing: true }];
    expect(render()).toMatch(/data-testid="count:\/git-repos">2</);
    app.repoStatuses = [clean, { ...clean, fetch_error: "offline" } as Partial<LibraryRepoStatus>];
    expect(render()).not.toContain("count:/git-repos");
  });

  it("marks a project holding a folder named like a repo skill", () => {
    const health = { in_sync: 1, project_newer: 0, center_newer: 0, diverged: 1, project_only: 0, not_linked: 1 };
    app.projects = [
      { id: "p1", name: "ios-my-app", path: "/w/ios-my-app", workspace_type: "project", skill_count: 3, sync_health: health },
    ];
    const html = render();
    app.projects = [];
    expect(html).toContain('title="1 not linked"');
  });
});
