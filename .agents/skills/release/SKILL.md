---
name: release
description: Cut and publish a Lumos release end to end — review commits since the last tag, update CHANGELOG.md, run `just release`, push the signed tag, monitor GitHub Actions, verify published release notes and assets, and run `just sync-packaging`. Use for /release, 'cut a release', 'trigger a new release', or 'publish vX.Y.Z'.
argument-hint: "[patch|minor|major|X.Y.Z]"
---

# Lumos Release

Run the complete Lumos release workflow from commit review through published GitHub Release artifacts, curated `CHANGELOG.md` release notes, and packaging SHA-256 sync.

`CHANGELOG.md` is the single source of truth for release notes: `.github/workflows/release.yml` extracts the `## [X.Y.Z]` section from `CHANGELOG.md` as the GitHub Release body, and `just release` refuses to tag if that heading is missing.

## Arguments

| Argument | Effect |
|----------|--------|
| `patch`, `minor`, `major` | SemVer bump relative to `Cargo.toml` |
| `X.Y.Z` or `vX.Y.Z` | Explicit target version |
| *(omitted)* | Inspect commits since the last tag and recommend a bump |

## Steps

### 1. Pre-flight & commit inventory

Check the branch, working tree, and commits since the last tag:

```bash
git status --short
git branch --show-current
last_tag="$(git describe --tags --abbrev=0 2>/dev/null || true)"
git log --oneline ${last_tag:+${last_tag}..}HEAD
```

Stop if:
- There are uncommitted changes outside `CHANGELOG.md`.
- There are no commits since `$last_tag`.
- You are not on `main` (unless explicitly asked).

### 2. Confirm version and publish authorization

If `$ARGUMENTS` does not specify a version, recommend one from the commits:
- Breaking change or user-visible default change (pre-1.0: `minor`; post-1.0: `major`)
- New user-facing feature (`minor`)
- Bug fixes, performance, or security hardening with no default changes (`patch`)

Because GitHub tag protection and immutable releases are enabled on `v*` tags, confirm the target version `vX.Y.Z` and authorization to push `--follow-tags` before tagging or pushing.

### 3. Update `CHANGELOG.md`

Read the commits (and diffs where needed) since `$last_tag` and prepend a new `## [X.Y.Z] - YYYY-MM-DD` section at the top of `CHANGELOG.md` in [Keep a Changelog](https://keepachangelog.com/) format:

- Group under only the headings that apply: `Breaking Changes`, `Security`, `Added`, `Changed`, `Fixed`, `Performance`.
- Write strictly for users upgrading Lumos: clearly call out user-facing features, config default changes, opt-in flags, and security/behavior fixes.
- Exclude CI/workflow plumbing, runner changes, agent skills, refactors, and test-only commits unless they change user-visible artifacts or installation behavior.
- Keep all text strictly generic (public repo hygiene).

### 4. Bump, check, commit, and tag

Run Lumos's release recipe:

```bash
just release <patch|minor|major|X.Y.Z>
```

This verifies `CHANGELOG.md` contains `## [X.Y.Z]`, bumps `Cargo.toml`, `Cargo.lock`, and `README.md`, runs `just check` (`fmt`, `clippy -D warnings`, `nextest`, doctests), commits `Cargo.toml`, `Cargo.lock`, `README.md`, and `CHANGELOG.md` as `chore(release): bump version to X.Y.Z`, and creates a signed tag `vX.Y.Z` (when `user.signingkey` is configured).

### 5. Push and monitor GitHub Actions

```bash
git push --follow-tags
```

List the triggered runs with `gh run list --limit 5` and monitor the `release` workflow (`vX.Y.Z`) until all jobs (`test`, `build-linux`, `build-macos`, `publish`) complete. Report immediately with job status and failure logs if any job fails or is cancelled.

### 6. Verify the published GitHub Release

Once `publish` succeeds, confirm the release notes and assets are live:

```bash
gh release view vX.Y.Z --json tagName,url,body,assets
```

Confirm:
- `body` matches the `## [X.Y.Z]` section from `CHANGELOG.md`.
- All four platform tarballs (`linux_x86_64`, `linux_aarch64`, `darwin_aarch64`, `darwin_x86_64`) and `checksums.txt` are attached.

### 7. Sync packaging manifests

Update `packaging/aur/lumos-bin/PKGBUILD` and `packaging/homebrew/lumos.rb` from the published `checksums.txt`:

```bash
just sync-packaging vX.Y.Z
```

Inspect `git diff packaging/`, then commit locally:

```bash
git add packaging/aur/lumos-bin/PKGBUILD packaging/homebrew/lumos.rb
git commit -m "build(packaging): populate lumos vX.Y.Z SHA-256 checksums"
```

Ask before pushing the packaging commit unless the user already authorized pushing post-release updates.
