#!/usr/bin/env bash
# Fill the dev HOME (see dev-isolated.sh) with test data for Git project
# skills: two clones in the library, each with a local bare repository as
# its remote, a same-named skill in both, a test project, and agent folders
# so Claude Code and Cursor count as installed.
#
#   scripts/dev-seed-repos.sh          # refuses if the test data exists
#   scripts/dev-seed-repos.sh --reset  # replace it
#
# Quit the dev app first. macOS / Linux only.
set -euo pipefail

cd "$(dirname "$0")/.."
DEV_HOME="$(scripts/dev-isolated.sh path)"
if [ "$DEV_HOME" = "$HOME" ] || [ -z "$DEV_HOME" ]; then
  echo "dev-seed-repos: refusing to seed the real home" >&2
  exit 1
fi
if pgrep -x skills-manager >/dev/null 2>&1; then
  echo "dev-seed-repos: quit the app first" >&2
  exit 1
fi

LIBRARY="$DEV_HOME/.skills-manager/skills"
REMOTES="$DEV_HOME/remotes"
PROJECT="$DEV_HOME/workspace/ios-my-app"

if [ -e "$REMOTES" ] && [ "${1:-}" != "--reset" ]; then
  echo "dev-seed-repos: $REMOTES exists; pass --reset to replace the test data" >&2
  exit 1
fi

git_test() { git -c user.name=test -c user.email=test@example.invalid "$@"; }

# seed <repo> <skill>...: a bare remote holding the skills, cloned into the library.
seed() {
  local repo=$1; shift
  local work
  work="$(mktemp -d)"
  git_test -C "$work" init -q -b main
  for skill in "$@"; do
    mkdir -p "$work/$skill"
    printf -- '---\nname: %s\ndescription: %s, a test skill from %s\n---\n# %s\n' \
      "$skill" "$skill" "$repo" "$skill" > "$work/$skill/SKILL.md"
  done
  git_test -C "$work" add -A
  git_test -C "$work" commit -q -m "seed $repo"
  rm -rf "$REMOTES/$repo.git" "$LIBRARY/$repo"
  git clone -q --bare "$work" "$REMOTES/$repo.git"
  git clone -q "$REMOTES/$repo.git" "$LIBRARY/$repo"
  rm -rf "$work"
}

mkdir -p "$LIBRARY" "$REMOTES" "$PROJECT/.claude/skills" "$DEV_HOME/.claude" "$DEV_HOME/.cursor"
seed skills-ios swiftui-review review
seed skills-android compose-review review

echo "dev-seed-repos: test data in $DEV_HOME"
echo "  library:  $LIBRARY (skills-ios, skills-android)"
echo "  remotes:  $REMOTES"
echo "  project:  $PROJECT"
