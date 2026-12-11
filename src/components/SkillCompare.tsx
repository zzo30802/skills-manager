import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChevronDown, CloudOff, FileCheck } from "lucide-react";
import {
  getSkillCompareAt,
  getSkillCompareVersions,
  type RepoSkillDiffList,
  type SkillCompareVersion,
  type SkillCompareVersions,
} from "../lib/tauri";
import { getErrorMessage } from "../lib/error";
import { shortRemote } from "../lib/repoStatus";
import { DetailEmptyPaper } from "./DetailPaper";
import { SkillSourceDiffViewer } from "./SkillSourceDiffViewer";

type Compared = RepoSkillDiffList & { missing: boolean };

/**
 * A Git project skill on disk side by side with a version of it the user
 * picks: its author's, for a skill moved in, else its remote's. View only:
 * what to take is the user's to copy.
 */
export function SkillCompare({ skillId, reloadKey }: { skillId: string; reloadKey: unknown }) {
  const { t } = useTranslation();
  // Each read is kept with what it was read for, so a stale one is not shown.
  const [versions, setVersions] = useState<{
    id: string;
    value: SkillCompareVersions | null;
    error: string | null;
  } | null>(null);
  const [picked, setPicked] = useState<string | null>(null);
  const [compared, setCompared] = useState<{
    id: string;
    sha: string;
    value: Compared | null;
    error: string | null;
  } | null>(null);

  useEffect(() => {
    let cancelled = false;
    getSkillCompareVersions(skillId)
      .then((value) => {
        if (!cancelled) setVersions({ id: skillId, value, error: null });
      })
      .catch((err) => {
        if (!cancelled) setVersions({ id: skillId, value: null, error: getErrorMessage(err, "") });
      });
    return () => {
      cancelled = true;
    };
  }, [skillId, reloadKey]);

  const read = versions?.id === skillId ? versions : null;
  const list: SkillCompareVersion[] = read?.value?.versions ?? [];
  const sha = list.find((v) => v.sha === picked)?.sha ?? list[0]?.sha ?? null;

  useEffect(() => {
    if (!sha) return;
    let cancelled = false;
    getSkillCompareAt(skillId, sha)
      .then((value) => {
        if (!cancelled) setCompared({ id: skillId, sha, value, error: null });
      })
      .catch((err) => {
        if (!cancelled) setCompared({ id: skillId, sha, value: null, error: getErrorMessage(err, "") });
      });
    return () => {
      cancelled = true;
    };
  }, [skillId, sha, read]);

  if (!read) return <DetailEmptyPaper loading text={t("common.loading")} />;
  const found = read.value;
  if (read.error || !found || found.error) {
    return (
      <DetailEmptyPaper
        icon={CloudOff}
        text={read.error || found?.error || t("mySkills.compare.nothing")}
      />
    );
  }
  if (found.not_fetched) return <DetailEmptyPaper icon={CloudOff} text={t("mySkills.compare.notFetched")} />;
  if (list.length === 0) return <DetailEmptyPaper icon={CloudOff} text={t("mySkills.compare.noVersions")} />;

  const author = found.side === "author";
  const shown = compared?.id === skillId && compared.sha === sha ? compared : null;
  let body;
  if (!shown) {
    body = <DetailEmptyPaper loading text={t("common.loading")} />;
  } else if (shown.error || shown.value?.error) {
    body = <DetailEmptyPaper icon={CloudOff} text={shown.error || shown.value?.error || ""} />;
  } else if (shown.value && shown.value.entries.length === 0) {
    body = <DetailEmptyPaper icon={FileCheck} text={t("mySkills.compare.same")} />;
  } else if (shown.value) {
    body = (
      <SkillSourceDiffViewer
        entries={shown.value.entries}
        truncated={shown.value.truncated}
        originalSide={t(author ? "mySkills.compare.sideAuthor" : "mySkills.compare.sideRemote")}
        updatedSide={t("mySkills.repoChanges.sideMine")}
      />
    );
  }

  return (
    <div className="space-y-3">
      <label className="block">
        <span className="mb-1 block text-[12px] text-muted">{t("mySkills.compare.version")}</span>
        <div className="relative">
          <select
            data-testid="compare-version"
            value={sha ?? ""}
            onChange={(e) => setPicked(e.target.value)}
            className="app-input h-[34px] w-full cursor-pointer appearance-none bg-background pr-8 dark:[color-scheme:dark]"
          >
            {list.map((v) => (
              <option key={v.sha} value={v.sha}>
                {versionLabel(v)}
                {v.start ? ` · ${t("mySkills.compare.start")}` : ""}
              </option>
            ))}
          </select>
          <ChevronDown className="pointer-events-none absolute right-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
        </div>
      </label>
      <div data-testid="repo-changes-hint" className="space-y-0.5 text-[12px] text-muted">
        <p>
          {t(author ? "mySkills.compare.authorHint" : "mySkills.compare.remoteHint", {
            label: author ? shortRemote(found.label) : found.label,
          })}
        </p>
        {found.total > list.length && (
          <p>{t("mySkills.compare.more", { count: list.length, total: found.total })}</p>
        )}
        {shown?.value?.missing && <p>{t("mySkills.compare.missing")}</p>}
      </div>
      {body}
    </div>
  );
}

function versionLabel(v: SkillCompareVersion) {
  const date = new Date(v.time * 1000).toLocaleDateString();
  return `${date} · ${v.sha.slice(0, 7)} · ${v.subject}`;
}
