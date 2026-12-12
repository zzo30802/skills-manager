import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { Loader2 } from "lucide-react";
import { useApp } from "../context/AppContext";
import { getErrorMessage } from "../lib/error";
import * as api from "../lib/tauri";

/** The setting the backend reads (`repo_library::MY_GIT_ACCOUNTS_KEY`). */
export const MY_GIT_ACCOUNTS_KEY = "my_git_accounts";

/**
 * The user's own git accounts and organizations: a clone in the library whose
 * remote names none of them is someone else's on the Git Repos page.
 */
export function MyAccountsSetting() {
  const { t } = useTranslation();
  const { refreshRepoStatus } = useApp();
  const [value, setValue] = useState("");
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    api
      .getSettings(MY_GIT_ACCOUNTS_KEY)
      .then((saved) => setValue(saved ?? ""))
      .catch(() => {});
  }, []);

  const save = async () => {
    setSaving(true);
    try {
      await api.setSettings(MY_GIT_ACCOUNTS_KEY, value.trim());
    } catch (error: unknown) {
      toast.error(getErrorMessage(error, t("common.error")));
      return;
    } finally {
      setSaving(false);
    }
    toast.success(t("settings.myAccounts.saved"));
    // The labels follow; failing to re-read them does not undo the save.
    refreshRepoStatus().catch(() => {});
  };

  return (
    <div className="px-4 py-3">
      <h3 className="text-[14px] font-semibold text-primary">{t("settings.myAccounts.title")}</h3>
      <p className="mt-0.5 mb-2 text-[12px] text-muted">{t("settings.myAccounts.description")}</p>
      <div className="flex flex-wrap items-center gap-2">
        <input
          type="text"
          value={value}
          onChange={(event) => setValue(event.target.value)}
          placeholder={t("settings.myAccounts.placeholder")}
          aria-label={t("settings.myAccounts.title")}
          className="app-input bg-background min-w-0 flex-1 font-mono"
        />
        <button
          type="button"
          onClick={() => void save()}
          disabled={saving}
          className="app-button-secondary gap-1.5 bg-surface-hover hover:bg-surface-active text-tertiary border-border"
        >
          {saving && <Loader2 className="h-3 w-3 animate-spin" />}
          {t("common.save")}
        </button>
      </div>
    </div>
  );
}
