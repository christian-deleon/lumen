# Security Policy

## Reporting a Vulnerability

Because Lumos runs in-process inside interactive user shells and manages command history, please report security issues privately rather than opening a public GitHub issue:

- Use GitHub's **Private Vulnerability Reporting** (**Security → Advisories → Report a vulnerability**) on this repository, or
- Email `christian@deleon.me` with reproduction steps and your `lumos doctor` output.

We aim to acknowledge reports within 72 hours.

## Security Model & Boundaries

- **Shared object loading (`share/lumos.bash`):** Before calling `enable -f`, the loader verifies that both `lumos.so` and its parent directory are owned by `root` or the current `EUID` and are not world-writable.
- **History & state file permissions:** Lumos creates `~/.local/state/lumos/` with mode `0700` and writes `history.tsv`, `stats.tsv`, `expand.fp`, and `trees/*.tsv` atomically with `0600` birth permissions and `O_NOFOLLOW`. Root shells inheriting a non-root user's `$HOME` / `$XDG_STATE_HOME` (for example under `sudo -s`) skip persisting state files into that directory.
- **Secret scrubbing (`history.scrub_secrets`):** Best-effort detection skips recording high-confidence literal tokens (GitHub, GitLab, Slack, Stripe, Anthropic/OpenAI, Google, AWS keys), JWTs, URL credentials, `Authorization`/`X-API-Key` headers, sensitive `KEY=value` assignments, and CLI secret flags (`--password`, `--token`, `curl -u user:pass`, `mysql -p...`) into Lumos's own `history.tsv` and `stats.tsv`, and filters fallback Bash history reads from ghost suggestions and `Ctrl+R`. Bash's native `HISTFILE` is still controlled by Bash (`HISTCONTROL=ignorespace` / `HISTIGNORE`).
- **Primary-prompt & terminal isolation:** Lumos hooks only activate on Bash's primary interactive `PS1` prompt (never inside `read -e`, heredocs, or `PS2` continuations), strip terminal control/escape/bidirectional sequences from rendered previews and pickers, and shell-quote filename completions and path ghost suggestions.
- **Subcommand tree probing (`Shift+Tab`):** Background keystroke probing (`features.auto_probe`) is disabled by default (`false`). Explicit `Shift+Tab` (and opt-in `auto_probe`) resolves binaries from absolute, non-world-writable `$PATH` directories, executes the verified binary path with `/` as working directory in an isolated session (`setsid`) with a 256 KiB output cap and process-group kill on exit/timeout, and never executes probe subprocesses as `root`.
- **Release verification:** `install.sh` validates release tags, verifies every downloaded archive against `checksums.txt` SHA-256 digests, extracts with `--no-same-owner --no-same-permissions`, and supports GitHub SLSA build-provenance verification via `gh attestation verify` (set `LUMOS_REQUIRE_ATTESTATION=1` to require it).
