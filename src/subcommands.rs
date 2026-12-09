//! Zero-latency subcommand catalog for common CLIs plus local `justfile` / `Makefile` discovery.
//!
//! Entries in each slice are ordered roughly by everyday frequency so ties break naturally
//! even before frecency stats accumulate.

use std::fs;
use std::path::Path;

/// Return built-in subcommands for `cmd` (already resolved past any shell alias), if known.
#[allow(clippy::too_many_lines)]
pub fn builtin_subcommands(cmd: &str) -> &'static [&'static str] {
    match cmd {
        "kubectl" => &[
            "get",
            "describe",
            "logs",
            "apply",
            "delete",
            "exec",
            "config",
            "rollout",
            "scale",
            "port-forward",
            "top",
            "events",
            "patch",
            "edit",
            "create",
            "explain",
            "diff",
            "wait",
            "cp",
            "debug",
            "auth",
            "api-resources",
            "api-versions",
            "cluster-info",
            "cordon",
            "uncordon",
            "drain",
            "taint",
            "label",
            "annotate",
            "kustomize",
            "run",
            "expose",
            "set",
            "autoscale",
            "version",
            "completion",
            "plugin",
        ],
        "git" => &[
            "status",
            "diff",
            "add",
            "commit",
            "push",
            "pull",
            "fetch",
            "switch",
            "checkout",
            "branch",
            "log",
            "rebase",
            "merge",
            "stash",
            "reset",
            "restore",
            "show",
            "cherry-pick",
            "worktree",
            "clone",
            "init",
            "remote",
            "tag",
            "revert",
            "bisect",
            "blame",
            "clean",
            "grep",
            "submodule",
            "config",
            "reflog",
            "rev-parse",
        ],
        "docker" => &[
            "ps", "compose", "run", "exec", "logs", "build", "images", "pull", "push", "stop",
            "start", "restart", "rm", "rmi", "inspect", "network", "volume", "system", "login",
            "logout", "tag", "buildx", "bake", "stats", "top", "cp", "prune", "info", "version",
        ],
        "cargo" => &[
            "check", "test", "build", "run", "clippy", "fmt", "nextest", "add", "remove", "update",
            "doc", "bench", "clean", "tree", "install", "publish", "init", "new", "search",
            "metadata", "audit", "zigbuild",
        ],
        "gh" => &[
            "pr",
            "issue",
            "repo",
            "run",
            "workflow",
            "release",
            "auth",
            "api",
            "browse",
            "status",
            "search",
            "gist",
            "label",
            "secret",
            "variable",
            "cache",
            "ssh-key",
            "extension",
            "config",
        ],
        "helm" => &[
            "list",
            "upgrade",
            "install",
            "uninstall",
            "template",
            "diff",
            "status",
            "history",
            "rollback",
            "show",
            "repo",
            "search",
            "pull",
            "push",
            "package",
            "lint",
            "dependency",
            "get",
            "values",
            "version",
        ],
        "flux" => &[
            "get",
            "reconcile",
            "logs",
            "events",
            "suspend",
            "resume",
            "check",
            "bootstrap",
            "create",
            "delete",
            "diff",
            "export",
            "install",
            "uninstall",
            "stats",
            "trace",
            "tree",
            "version",
        ],
        "tofu" | "terraform" => &[
            "plan",
            "apply",
            "init",
            "validate",
            "fmt",
            "destroy",
            "state",
            "output",
            "import",
            "providers",
            "workspace",
            "show",
            "refresh",
            "graph",
            "console",
            "test",
            "version",
        ],
        "aws" => &[
            "s3",
            "sts",
            "ec2",
            "eks",
            "iam",
            "ssm",
            "logs",
            "lambda",
            "rds",
            "ecr",
            "ecs",
            "secretsmanager",
            "kms",
            "route53",
            "cloudformation",
            "cloudfront",
            "dynamodb",
            "sqs",
            "sns",
            "sso",
            "configure",
        ],
        "go" => &[
            "test", "build", "run", "mod", "vet", "fmt", "get", "install", "generate", "doc",
            "env", "list", "tool", "work", "clean", "version",
        ],
        "rustup" => &[
            "update",
            "show",
            "target",
            "component",
            "toolchain",
            "default",
            "override",
            "run",
            "which",
            "self",
        ],
        "uv" => &[
            "run", "sync", "add", "remove", "lock", "pip", "venv", "python", "tool", "init",
            "build", "publish", "cache", "tree", "self",
        ],
        "npm" | "pnpm" | "yarn" => &[
            "run", "install", "test", "build", "dev", "add", "remove", "update", "outdated",
            "audit", "exec", "init", "publish", "list", "cache",
        ],
        "brew" => &[
            "install",
            "upgrade",
            "update",
            "uninstall",
            "search",
            "info",
            "list",
            "outdated",
            "cleanup",
            "doctor",
            "services",
            "tap",
            "untap",
            "bundle",
            "deps",
        ],
        "apt" | "apt-get" => &[
            "update",
            "upgrade",
            "install",
            "remove",
            "purge",
            "autoremove",
            "search",
            "show",
            "list",
            "full-upgrade",
        ],
        "systemctl" => &[
            "status",
            "restart",
            "start",
            "stop",
            "reload",
            "enable",
            "disable",
            "daemon-reload",
            "list-units",
            "list-timers",
            "cat",
            "edit",
            "is-active",
            "failed",
        ],
        "tmux" => &[
            "attach",
            "ls",
            "new",
            "new-session",
            "kill-session",
            "kill-server",
            "list-sessions",
            "list-windows",
            "list-panes",
            "source-file",
            "show-options",
            "set-option",
            "send-keys",
            "capture-pane",
            "select-window",
            "select-pane",
            "split-window",
            "rename-window",
            "rename-session",
        ],
        "skaffold" => &[
            "dev", "run", "debug", "build", "render", "deploy", "delete", "diagnose", "init",
            "verify", "version",
        ],
        "dot" => &["update", "install", "profile", "agent", "status", "help"],
        "wto" => &[
            "new", "open", "ls", "rm", "close", "profile", "send", "claim", "layout", "status",
        ],
        "gt" => &[
            "issue",
            "pr",
            "repo",
            "release",
            "label",
            "milestone",
            "auth",
            "api",
            "browse",
        ],
        "td" => &[
            "today", "inbox", "upcoming", "add", "done", "list", "projects", "labels", "filters",
        ],
        "lumen" => &[
            "status",
            "init",
            "reload",
            "import-history",
            "dedup-history",
        ],
        "tailscale" => &[
            "status", "up", "down", "ip", "ping", "netcheck", "ssh", "funnel", "serve", "logout",
        ],
        "netbird" => &["status", "up", "down", "login", "ssh", "version"],
        "ip" => &["addr", "route", "link", "neigh", "rule", "netns"],
        "nmcli" => &["device", "connection", "general", "radio", "networking"],
        "omarchy" => &[
            "refresh", "update", "theme", "font", "pkg", "dev", "agent", "shell", "version",
        ],
        _ => &[],
    }
}

/// Return built-in second-level subcommands / resource types for `(cmd, sub)`, if known.
#[allow(clippy::too_many_lines)]
pub fn builtin_nested_subcommands(cmd: &str, sub: &str) -> &'static [&'static str] {
    match (cmd, sub) {
        ("flux", "resume" | "suspend") => &[
            "kustomization",
            "helmrelease",
            "source",
            "alert",
            "alert-provider",
            "artifact",
            "image",
            "receiver",
        ],
        ("flux", "reconcile" | "get" | "create" | "delete" | "export") => &[
            "kustomization",
            "helmrelease",
            "source",
            "all",
            "sources",
            "alert",
            "alert-provider",
            "artifact",
            "image",
            "receiver",
            "secret",
        ],
        ("flux", "diff") => &["kustomization", "artifact"],
        ("kubectl", "get" | "describe" | "delete" | "edit" | "patch" | "label" | "annotate") => &[
            "pods",
            "deployments",
            "services",
            "nodes",
            "namespaces",
            "ingress",
            "configmaps",
            "secrets",
            "events",
            "jobs",
            "cronjobs",
            "statefulsets",
            "daemonsets",
            "replicasets",
            "pvc",
            "pv",
            "kustomizations",
            "helmreleases",
            "all",
        ],
        ("kubectl", "rollout") => &["status", "restart", "history", "undo", "pause", "resume"],
        ("kubectl", "config") => &[
            "use-context",
            "get-contexts",
            "current-context",
            "view",
            "set-context",
            "delete-context",
        ],
        ("kubectl", "top") => &["pods", "nodes"],
        ("kubectl", "auth") => &["can-i", "whoami", "reconcile"],
        ("docker", "compose") => &[
            "up", "down", "ps", "logs", "build", "restart", "exec", "pull", "stop", "start", "run",
            "config", "top", "images",
        ],
        ("docker", "system") => &["prune", "df", "info", "events"],
        ("docker", "network" | "volume") => &["ls", "inspect", "rm", "prune", "create"],
        ("docker", "buildx") => &["build", "bake", "ls", "inspect", "create", "use", "rm"],
        ("gh", "pr") => &[
            "list", "view", "create", "checkout", "merge", "checks", "diff", "review", "edit",
            "close", "reopen", "status",
        ],
        ("gh", "issue") => &[
            "list", "view", "create", "edit", "close", "reopen", "comment", "status",
        ],
        ("gh", "repo") => &[
            "view", "clone", "create", "edit", "list", "fork", "sync", "delete",
        ],
        ("gh", "run") => &["list", "view", "watch", "rerun", "cancel", "download"],
        ("gh", "release") => &["list", "view", "create", "delete", "download", "upload"],
        ("gh", "auth") => &["status", "login", "logout", "refresh", "token"],
        ("git", "worktree") => &["list", "add", "remove", "prune", "move", "lock", "unlock"],
        ("git", "stash") => &["push", "pop", "apply", "list", "show", "drop", "clear"],
        ("git", "remote") => &["add", "remove", "rename", "set-url", "show", "prune"],
        ("git", "submodule") => &["update", "status", "init", "sync", "add", "foreach"],
        ("helm", "repo") => &["add", "update", "list", "remove", "index"],
        ("helm", "dependency") => &["update", "build", "list"],
        ("tofu" | "terraform", "state") => &["list", "show", "mv", "rm", "pull", "push"],
        ("tofu" | "terraform", "workspace") => &["list", "select", "new", "delete", "show"],
        ("cargo", "nextest") => &["run", "list"],
        ("dot", "profile") => &["list", "show", "use"],
        ("dot", "agent") => &["link", "unlink", "status", "list"],
        ("wto", "claim") => &["status", "list", "add", "rm", "clear"],
        ("gt", "issue" | "pr") => &["list", "view", "create", "edit", "close", "comment"],
        ("aws", "s3") => &["ls", "cp", "sync", "rm", "mb", "rb"],
        ("aws", "sts") => &["get-caller-identity", "assume-role"],
        ("aws", "eks") => &["update-kubeconfig", "list-clusters", "describe-cluster"],
        ("aws", "sso") => &["login", "logout"],
        _ => &[],
    }
}

/// Known root commands in the built-in subcommand catalog.
pub const BUILTIN_CATALOG_COMMANDS: &[&str] = &[
    "kubectl",
    "git",
    "docker",
    "cargo",
    "gh",
    "helm",
    "flux",
    "tofu",
    "terraform",
    "aws",
    "go",
    "rustup",
    "uv",
    "npm",
    "pnpm",
    "yarn",
    "brew",
    "apt",
    "apt-get",
    "systemctl",
    "tmux",
    "skaffold",
    "dot",
    "wto",
    "gt",
    "td",
    "lumen",
    "tailscale",
    "netbird",
    "ip",
    "nmcli",
    "omarchy",
];

/// Enumerate all built-in `<cmd> <sub>` and `<cmd> <sub> <sub2>` command paths for fuzzy search
/// and catalog browsing (zero subprocesses).
pub fn builtin_command_paths() -> Vec<String> {
    let mut out = Vec::with_capacity(512);
    for &cmd in BUILTIN_CATALOG_COMMANDS {
        for &sub in builtin_subcommands(cmd) {
            out.push(format!("{cmd} {sub}"));
            for &sub2 in builtin_nested_subcommands(cmd, sub) {
                out.push(format!("{cmd} {sub} {sub2}"));
            }
        }
    }
    out
}

/// Discover dynamic local targets for `just` (from `justfile`/`Justfile`) or `make`
/// (from `Makefile`/`makefile`) in `cwd`. Fast filesystem-only read, no subprocesses.
pub fn dynamic_local_subcommands(cmd: &str, cwd: &Path) -> Vec<String> {
    match cmd {
        "just" => discover_just_recipes(cwd),
        "make" => discover_make_targets(cwd),
        _ => Vec::new(),
    }
}

fn discover_just_recipes(cwd: &Path) -> Vec<String> {
    const NAMES: [&str; 4] = ["justfile", "Justfile", ".justfile", ".Justfile"];
    let Some(content) = NAMES
        .iter()
        .find_map(|name| fs::read_to_string(cwd.join(name)).ok())
    else {
        return Vec::new();
    };
    parse_just_recipes(&content)
}

fn parse_just_recipes(content: &str) -> Vec<String> {
    let mut recipes = Vec::new();
    for raw in content.lines() {
        let line = raw.trim_end();
        if line.is_empty()
            || line.starts_with(char::is_whitespace)
            || line.starts_with('#')
            || line.starts_with('[')
            || line.starts_with("set ")
            || line.starts_with("export ")
            || line.starts_with("alias ")
            || line.starts_with("import")
            || line.starts_with("mod ")
        {
            continue;
        }
        let cleaned = line.strip_prefix('@').unwrap_or(line);
        let Some((head, rest)) = cleaned.split_once(':') else {
            continue;
        };
        // Skip variable assignments (`foo := bar`).
        if rest.starts_with('=') {
            continue;
        }
        let name = head.split_whitespace().next().unwrap_or("");
        if !name.is_empty()
            && !name.starts_with('_')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && !recipes.iter().any(|r| r == name)
        {
            recipes.push(name.to_string());
        }
    }
    recipes
}

fn discover_make_targets(cwd: &Path) -> Vec<String> {
    const NAMES: [&str; 3] = ["Makefile", "makefile", "GNUmakefile"];
    let Some(content) = NAMES
        .iter()
        .find_map(|name| fs::read_to_string(cwd.join(name)).ok())
    else {
        return Vec::new();
    };
    parse_make_targets(&content)
}

fn parse_make_targets(content: &str) -> Vec<String> {
    let mut targets = Vec::new();
    for raw in content.lines() {
        if raw.is_empty()
            || raw.starts_with(char::is_whitespace)
            || raw.starts_with('#')
            || raw.starts_with('.')
        {
            continue;
        }
        let Some((head, rest)) = raw.split_once(':') else {
            continue;
        };
        if rest.starts_with('=') {
            continue;
        }
        let name = head.trim();
        if !name.is_empty()
            && !name.contains(' ')
            && !name.contains('$')
            && !name.contains('%')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
            && !targets.iter().any(|t| t == name)
        {
            targets.push(name.to_string());
        }
    }
    targets
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn builtin_catalog_covers_core_clis() {
        assert!(builtin_subcommands("kubectl").contains(&"get"));
        assert!(builtin_subcommands("git").contains(&"status"));
        assert!(builtin_subcommands("cargo").contains(&"clippy"));
        assert_eq!(builtin_subcommands("unknown-cli-xyz"), &[] as &[&str]);
    }

    #[test]
    fn parses_justfile_recipes_and_ignores_private_and_variables() {
        let justfile = r#"
set shell := ["bash", "-cu"]
export RUST_LOG := "debug"
version := "0.2.0"

# Run full checks
check: fmt clippy test

@build target="release":
    cargo build

_helper:
    echo hidden
"#;
        assert_eq!(parse_just_recipes(justfile), vec!["check", "build"]);
    }

    #[test]
    fn parses_makefile_targets_and_ignores_special_and_vars() {
        let makefile = r"
.PHONY: build test
CC := gcc
build:
	$(CC) main.c
test: build
	./a.out
%.o: %.c
	$(CC) -c $<
";
        assert_eq!(parse_make_targets(makefile), vec!["build", "test"]);
    }
}
