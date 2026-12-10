---
name: release
description: Cut and publish a Lumos release end to end via a release PR — review commits since the last tag, update CHANGELOG.md, run `just release-prep`, open and merge the release PR into `main`, tag `origin/main` with `just release-tag`, monitor GitHub Actions, verify published release notes and assets, and open and merge a packaging PR via `just sync-packaging`. Use for /release, 'cut a release', 'trigger a new release', or 'publish vX.Y.Z'.
argument-hint: "[patch|minor|major|X.Y.Z]"
---

# Lumos Release

Run the complete Lumos release workflow from commit review through a merged release PR, signed tag on `main`, published GitHub Release artifacts, and a merged follow-up packaging SHA-256 PR.

`CHANGELOG.md` is the single source of truth for release notes: `.github/workflows/release.yml` extracts the `## [X.Y.Z]` section from `CHANGELOG.md` as the GitHub Release body, and both `just release-prep` and `just release-tag` refuse to proceed if that heading is missing.

## Arguments

| Argument                  | Effect                                                  |
| ------------------------- | ------------------------------------------------------- |
| `patch`, `minor`, `major` | SemVer bump relative to `Cargo.toml`                    |
| `X.Y.Z` or `vX.Y.Z`       | Explicit target version                                 |
| _(omitted)_               | Inspect commits since the last tag and recommend a bump |

## Steps

### 1. Pre-flight & commit inventory

Fetch the latest remote refs and inspect the working tree and commits since the last tag on `origin/main`:

```bash
git fetch origin --tags
git status --short
last_tag="$(git describe --tags --abbrev=0 origin/main 2>/dev/null || true)"
git log --oneline ${last_tag:+${last_tag}..}origin/main
```

Stop if:

- There are uncommitted changes outside `CHANGELOG.md`.
- There are no commits since `$last_tag` on `origin/main`.

This workflow does not require checking out `main` locally, so it works cleanly from linked worktrees.

### 2. Confirm version and publish authorization

If `$ARGUMENTS` does not specify a version, inspect the commit diffs and recommend one:

- Breaking change or user-visible default change (pre-1.0: `minor`; post-1.0: `major`)
- New user-facing feature (`minor`)
- Bug fixes, performance, or security hardening with no default changes (`patch`)

Because `main` enforces required CI checks and `v*` tags have tag protection and immutable releases, confirm with the user once before pushing or tagging:

- Target version `vX.Y.Z`.
- Authorization to run the full workflow end to end: push the release branch, open and merge the release PR into `main`, push the signed `vX.Y.Z` tag, and open and merge the post-release packaging PR.

Once the user approves, execute Steps 3 through 7 straight through without pausing for further confirmation unless a check, build, or publish step fails.

### 3. Branch from `origin/main` & update `CHANGELOG.md`

Create a short-lived release branch from `origin/main`:

```bash
git switch -c chore/release-X.Y.Z origin/main
```

Read the commits (and diffs where needed) since `$last_tag` and update `CHANGELOG.md` in [Keep a Changelog 2.0.0](https://keepachangelog.com/en/2.0.0/) format by moving upcoming notes into a new `## [X.Y.Z] - YYYY-MM-DD` section directly under a fresh empty `## [Unreleased]` heading:

- Group strictly under the six Keep a Changelog headings that apply: `Added`, `Changed`, `Deprecated`, `Removed`, `Fixed`, `Security` (put performance improvements under `Changed`).
- Mark breaking changes inline with a `**Breaking:**` prefix under `Changed` or `Removed` rather than creating a separate section; lead `Security` entries with `CVE-YYYY-NNNNN:` when a CVE applies.
- Update the `[Unreleased]` link at the bottom of `CHANGELOG.md` to compare `vX.Y.Z...HEAD` and add `[X.Y.Z]: https://github.com/christian-deleon/lumos/compare/$last_tag...vX.Y.Z`.
- Write strictly for users upgrading Lumos: clearly call out user-facing features, config default changes, opt-in flags, and security/behavior fixes.
- Exclude CI/workflow plumbing, runner changes, agent skills, refactors, and test-only commits unless they change user-visible artifacts or installation behavior.
- Keep all text strictly generic (public repo hygiene).

### 4. Prep release commit, open PR, and merge into `main`

Run Lumos's release prep recipe:

```bash
just release-prep <patch|minor|major|X.Y.Z>
```

This verifies `CHANGELOG.md` contains `## [X.Y.Z]`, bumps `Cargo.toml`, `Cargo.lock`, and `README.md`, runs `just check` (`fmt`, `clippy -D warnings`, `nextest`, doctests), and commits `Cargo.toml`, `Cargo.lock`, `README.md`, and `CHANGELOG.md` as `chore(release): bump version to X.Y.Z`.

Push the release branch and open a PR into `main`:

```bash
git push -u origin chore/release-X.Y.Z
gh pr create --base main --title "chore(release): bump version to X.Y.Z" --body "Prepare Lumos vX.Y.Z release."
```

Monitor the PR's required `CI` check (`Preflight (PR Title & Docs)`, `Rust Checks (Linux)`, `Rust Tests (macOS)`, `Security & Shell Lint`) directly with `gh pr checks` until all pass (never open a browser or delegate to a subagent without shell access). Once green, merge the PR into `main` (`gh pr merge --squash --delete-branch`).

### 5. Tag `origin/main`, push tag, and monitor release workflow

Once the release PR is merged, tag the merged commit on `origin/main` and push only the tag:

```bash
just release-tag
git push origin vX.Y.Z
```

`just release-tag` fetches `origin`, verifies `origin/main` has matching `Cargo.toml` and `CHANGELOG.md` entries, and creates the signed `vX.Y.Z` tag (when `user.signingkey` is configured) on `origin/main`.

List the triggered runs with `gh run list --workflow release.yml --limit 5` and monitor the `release` workflow (`vX.Y.Z`) directly with `gh run view <id>` until all jobs (`test`, `build-linux`, `build-macos`, `publish`) complete. Report immediately with job status and failure logs if any job fails or is cancelled.

### 6. Verify the published GitHub Release

Once `publish` succeeds, confirm the release notes and assets are live:

```bash
gh release view vX.Y.Z --json tagName,url,body,assets
```

Confirm:

- `body` matches the `## [X.Y.Z]` section from `CHANGELOG.md`.
- All four platform tarballs (`linux_x86_64`, `linux_aarch64`, `darwin_aarch64`, `darwin_x86_64`) and `checksums.txt` are attached.

### 7. Sync packaging manifests via PR

Create a follow-up branch from `origin/main` and update `packaging/aur/lumos-bin/PKGBUILD` and `packaging/homebrew/lumos.rb` from the published `checksums.txt`:

```bash
git fetch origin
git switch -c build/packaging-X.Y.Z origin/main
just sync-packaging vX.Y.Z
```

Inspect `git diff packaging/`, commit locally, push, open the PR, wait for its `CI` check to pass via `gh pr checks`, and merge it into `main`:

```bash
git add packaging/aur/lumos-bin/PKGBUILD packaging/homebrew/lumos.rb
git commit -m "build(packaging): populate lumos vX.Y.Z SHA-256 checksums"
git push -u origin build/packaging-X.Y.Z
gh pr create --base main --title "build(packaging): populate lumos vX.Y.Z SHA-256 checksums" --body "Sync AUR and Homebrew SHA-256 digests from the published vX.Y.Z release."
gh pr merge --squash --delete-branch
```
