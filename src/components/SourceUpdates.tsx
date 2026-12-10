import { useState } from "react";
import { useTranslation } from "react-i18next";
import { ChevronDown, ChevronRight, Loader2 } from "lucide-react";
import * as api from "../lib/tauri";
import { shortRemote } from "../lib/repoStatus";
import { hasUnseenChange } from "../lib/sourceUpdates";
import type { AuthorUpdates, NewSkill, RepoSourceUpdates, SourceChange, TrackedSkill } from "../lib/tauri";

const smallButton = "app-button-secondary h-6 shrink-0 gap-1 px-2 py-0 text-[12px]";

/** The last folder of a `/`-separated path. */
const lastFolder = (path: string) => path.split("/").pop() || path;

interface Props {
  updates: RepoSourceUpdates;
  /** Skill id → name, for the copies the app knows. */
  names: Map<string, string>;
  /** Runs an action, then refreshes; `key` marks which button is busy. */
  run: (key: string, action: () => Promise<string | undefined>) => Promise<void>;
  busy: string | null;
}

/**
 * Under one of my repos: what the authors of the skills moved into it did
 * since. Changes not looked at, new skills next to the ones taken (those a
 * taken skill calls first, the rest folded), and the skills no longer
 * followed. Only reminds: nothing here changes the repo.
 */
export function SourceUpdates({ updates, names, run, busy }: Props) {
  const { t } = useTranslation();
  if (updates.error) {
    return (
      <p className="mt-1 break-words pl-[26px] text-[12px] text-danger">
        {t("gitRepos.sources.readError", { error: updates.error })}
      </p>
    );
  }
  return (
    <>
      {updates.authors.map((author) => (
        <Author
          key={`${author.url}#${author.branch ?? ""}`}
          repo={updates.repo}
          author={author}
          names={names}
          run={run}
          busy={busy}
        />
      ))}
    </>
  );
}

function Author({
  repo,
  author,
  names,
  run,
  busy,
}: {
  repo: string;
  author: AuthorUpdates;
  names: Map<string, string>;
  run: Props["run"];
  busy: string | null;
}) {
  const { t } = useTranslation();
  const [showOther, setShowOther] = useState(false);
  const [showUntracked, setShowUntracked] = useState(false);
  const id = `${repo}:${author.url}#${author.branch ?? ""}`;

  const nameOf = (skill: TrackedSkill) =>
    (skill.skill_id && names.get(skill.skill_id)) || lastFolder(skill.path);
  const followed = author.skills.filter((skill) => skill.tracked);
  const untracked = author.skills.filter((skill) => !skill.tracked);
  const changed = followed.filter(hasUnseenChange);
  const unreadable = followed.filter(
    (skill) => skill.change.kind === "missing_source" || skill.change.kind === "error"
  );
  const newSkills = author.new_skills.filter((skill) => !skill.seen);
  const called = newSkills.filter((skill) => skill.called_by.length > 0);
  const other = newSkills.filter((skill) => skill.called_by.length === 0);
  const notFetched = author.latest === null && followed.length > 0;
  const nothing =
    !notFetched && changed.length === 0 && unreadable.length === 0 && newSkills.length === 0;

  const changeLabel = (change: SourceChange) => {
    switch (change.kind) {
      case "changed":
        return t("gitRepos.sources.changed", { count: change.files });
      case "renamed":
        return t("gitRepos.sources.renamed", { to: change.to });
      case "removed":
        return t("gitRepos.sources.removed");
      case "missing_source":
        return t("gitRepos.sources.missingSource");
      case "error":
        return t("gitRepos.sources.error", { error: change.message });
      default:
        return "";
    }
  };

  const calledBy = (skill: NewSkill) =>
    skill.called_by
      .map((path) => {
        const copy = author.skills.find((s) => s.path === path);
        return copy ? nameOf(copy) : lastFolder(path);
      })
      .join(", ");

  const seenChange = (skill: TrackedSkill) =>
    run(`seen:${skill.key}`, async () => {
      await api.markSourceUpdatesSeen([{ key: skill.key, fingerprint: skill.fingerprint! }], []);
      return undefined;
    });
  const seenNew = () =>
    run(`seen-new:${id}`, async () => {
      await api.markSourceUpdatesSeen(
        [],
        newSkills.map((skill) => skill.key)
      );
      return undefined;
    });
  const setTracked = (skill: TrackedSkill, tracked: boolean) =>
    run(`track:${skill.key}`, async () => {
      await api.setSourceTracked(skill.key, tracked);
      return undefined;
    });

  const spinner = (key: string) => busy === key && <Loader2 className="h-3 w-3 animate-spin" />;

  return (
    <div className="mt-2 space-y-1 pl-[26px]" data-testid={`sources:${id}`}>
      <p className="text-[12px] text-secondary">
        <span title={author.url}>{t("gitRepos.sources.author", { source: shortRemote(author.url) })}</span>
        {author.fetched_at !== null && (
          <span className="text-muted">
            {" · "}
            {t("gitRepos.sources.lastChecked", { time: new Date(author.fetched_at).toLocaleString() })}
          </span>
        )}
      </p>
      {author.fetch_error && (
        <p className="break-words text-[12px] text-danger">
          {t("gitRepos.sources.fetchFailed", { error: author.fetch_error })}
        </p>
      )}
      {notFetched && !author.fetch_error && (
        <p className="text-[12px] text-muted">{t("gitRepos.sources.notFetched")}</p>
      )}
      {nothing && <p className="text-[12px] text-muted">{t("gitRepos.sources.none")}</p>}

      {[...changed, ...unreadable].map((skill) => (
        <div key={skill.key} className="flex items-center gap-3">
          <span className="min-w-0 shrink-0 truncate text-[12px] text-primary" title={skill.path}>
            {nameOf(skill)}
          </span>
          <span
            className={
              skill.change.kind === "error" || skill.change.kind === "missing_source"
                ? "min-w-0 flex-1 break-words text-[12px] text-amber-600 dark:text-amber-400"
                : "min-w-0 flex-1 truncate text-[12px] text-sky-700 dark:text-sky-300"
            }
          >
            {changeLabel(skill.change)}
          </span>
          {skill.fingerprint !== null && (
            <button type="button" className={smallButton} disabled={busy !== null} onClick={() => void seenChange(skill)}>
              {spinner(`seen:${skill.key}`)}
              {t("gitRepos.sources.seen")}
            </button>
          )}
          <button
            type="button"
            className={smallButton}
            disabled={busy !== null}
            onClick={() => void setTracked(skill, false)}
          >
            {spinner(`track:${skill.key}`)}
            {t("gitRepos.sources.untrack")}
          </button>
        </div>
      ))}

      {newSkills.length > 0 && (
        <div className="flex items-start gap-3">
          <div className="min-w-0 flex-1 space-y-1">
            {called.map((skill) => (
              <p key={skill.key} className="text-[12px] text-sky-700 dark:text-sky-300" title={skill.path}>
                {t("gitRepos.sources.newCalled", { name: skill.name, by: calledBy(skill) })}
              </p>
            ))}
            {other.length > 0 && (
              <>
                <button
                  type="button"
                  className="inline-flex items-center gap-1 text-[12px] text-secondary hover:text-primary"
                  aria-expanded={showOther}
                  onClick={() => setShowOther((open) => !open)}
                >
                  {showOther ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
                  {t("gitRepos.sources.otherNew", { count: other.length })}
                </button>
                {showOther &&
                  other.map((skill) => (
                    <p key={skill.key} className="pl-4 font-mono text-[12px] text-secondary">
                      {skill.path}
                    </p>
                  ))}
              </>
            )}
          </div>
          <button type="button" className={smallButton} disabled={busy !== null} onClick={() => void seenNew()}>
            {spinner(`seen-new:${id}`)}
            {t("gitRepos.sources.seen")}
          </button>
        </div>
      )}

      {untracked.length > 0 && (
        <>
          <button
            type="button"
            className="inline-flex items-center gap-1 text-[12px] text-secondary hover:text-primary"
            aria-expanded={showUntracked}
            onClick={() => setShowUntracked((open) => !open)}
          >
            {showUntracked ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
            {t("gitRepos.sources.untracked", { count: untracked.length })}
          </button>
          {showUntracked &&
            untracked.map((skill) => (
              <div key={skill.key} className="flex items-center gap-3 pl-4">
                <span className="min-w-0 flex-1 truncate text-[12px] text-secondary" title={skill.path}>
                  {nameOf(skill)}
                </span>
                <button
                  type="button"
                  className={smallButton}
                  disabled={busy !== null}
                  onClick={() => void setTracked(skill, true)}
                >
                  {spinner(`track:${skill.key}`)}
                  {t("gitRepos.sources.retrack")}
                </button>
              </div>
            ))}
        </>
      )}
    </div>
  );
}
