// @vitest-environment jsdom
import { renderToStaticMarkup } from "react-dom/server";
import { MemoryRouter } from "react-router-dom";
import { describe, expect, it, vi } from "vitest";
import { Sidebar } from "./Sidebar";

vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key }) }));
vi.mock("../lib/tauri", () => ({ getSettings: vi.fn() }));
// Lists are empty and everything else in the context is a function.
vi.mock("../context/AppContext", () => ({
  useApp: () =>
    new Proxy({} as Record<string, unknown>, {
      get: (_, key) => {
        if (["presets", "tools", "projects", "managedSkills"].includes(String(key))) return [];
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
});
