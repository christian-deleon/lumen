# Security Policy

## Reporting a Vulnerability

Because Lumos runs in-process inside interactive user shells and manages command history, please report security issues privately rather than opening a public GitHub issue:

- Use GitHub's **Private Vulnerability Reporting** (**Security → Advisories → Report a vulnerability**) on this repository, or
- Email `christian@deleon.me` with reproduction steps and your `lumos doctor` output.

We aim to acknowledge reports within 72 hours.

## Security Model & Boundaries

- **History & state file permissions:** Lumos writes `~/.local/state/lumos/history.tsv` and `~/.local/state/lumos/stats.tsv` with mode `0600` inside a `0700` state directory.
- **Secret scrubbing (`history.scrub_secrets`):** Best-effort detection skips recording high-confidence literal tokens, JWTs, URL credentials, `Authorization` headers, and sensitive `KEY=value` assignments into Lumos's own `history.tsv` and `stats.tsv`. Bash's native `HISTFILE` is still controlled by Bash (`HISTCONTROL=ignorespace` / `HISTIGNORE`).
- **Subcommand tree probing (`Shift+Tab`):** Live `--help` discovery only probes executables resolved on `$PATH` (never relative or explicit paths like `./script.sh`) and restricts positional `help` fallback to an allowlist of known multi-command CLIs.
- **Release verification:** `install.sh` verifies every downloaded archive against the release's `checksums.txt` SHA-256 digest before installing.
