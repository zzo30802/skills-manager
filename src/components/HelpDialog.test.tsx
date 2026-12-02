import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { HelpDialog } from "./HelpDialog";

vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key }) }));
vi.mock("../context/AppContext", () => ({ useApp: () => ({ helpOpen: true, closeHelp: () => {} }) }));

describe("HelpDialog", () => {
  it("leaves the hidden backup feature out of the guide", () => {
    const html = renderToStaticMarkup(<HelpDialog />);
    expect(html).not.toContain("help.items.backup");
    expect(html).toContain("help.items.projects.title");
    expect(html).toContain("help.items.settings.title");
  });
});
