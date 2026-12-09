//! Static built-in subcommand tables for common CLIs.
//!
//! Entries in each slice are ordered roughly by everyday frequency so ties break naturally
//! even before frecency stats accumulate.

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

const TOFU_SUBCOMMANDS: &[&str] = &[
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
];

const NODE_PKG_SUBCOMMANDS: &[&str] = &[
    "run", "install", "test", "build", "dev", "add", "remove", "update", "outdated", "audit",
    "exec", "init", "publish", "list", "cache",
];

const APT_SUBCOMMANDS: &[&str] = &[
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
];

const SUBCOMMAND_TABLE: &[(&str, &[&str])] = &[
    (
        "kubectl",
        &[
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
    ),
    (
        "git",
        &[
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
    ),
    (
        "docker",
        &[
            "ps", "compose", "run", "exec", "logs", "build", "images", "pull", "push", "stop",
            "start", "restart", "rm", "rmi", "inspect", "network", "volume", "system", "login",
            "logout", "tag", "buildx", "bake", "stats", "top", "cp", "prune", "info", "version",
        ],
    ),
    (
        "cargo",
        &[
            "check", "test", "build", "run", "clippy", "fmt", "nextest", "add", "remove", "update",
            "doc", "bench", "clean", "tree", "install", "publish", "init", "new", "search",
            "metadata", "audit", "zigbuild",
        ],
    ),
    (
        "gh",
        &[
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
    ),
    (
        "helm",
        &[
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
    ),
    (
        "flux",
        &[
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
    ),
    ("tofu", TOFU_SUBCOMMANDS),
    ("terraform", TOFU_SUBCOMMANDS),
    (
        "aws",
        &[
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
    ),
    (
        "go",
        &[
            "test", "build", "run", "mod", "vet", "fmt", "get", "install", "generate", "doc",
            "env", "list", "tool", "work", "clean", "version",
        ],
    ),
    (
        "rustup",
        &[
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
    ),
    (
        "uv",
        &[
            "run", "sync", "add", "remove", "lock", "pip", "venv", "python", "tool", "init",
            "build", "publish", "cache", "tree", "self",
        ],
    ),
    ("npm", NODE_PKG_SUBCOMMANDS),
    ("pnpm", NODE_PKG_SUBCOMMANDS),
    ("yarn", NODE_PKG_SUBCOMMANDS),
    (
        "brew",
        &[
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
    ),
    ("apt", APT_SUBCOMMANDS),
    ("apt-get", APT_SUBCOMMANDS),
    (
        "systemctl",
        &[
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
    ),
    (
        "tmux",
        &[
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
    ),
    (
        "skaffold",
        &[
            "dev", "run", "debug", "build", "render", "deploy", "delete", "diagnose", "init",
            "verify", "version",
        ],
    ),
    (
        "dot",
        &["update", "install", "profile", "agent", "status", "help"],
    ),
    (
        "wto",
        &[
            "new", "open", "ls", "rm", "close", "profile", "send", "claim", "layout", "status",
        ],
    ),
    (
        "gt",
        &[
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
    ),
    (
        "td",
        &[
            "today", "inbox", "upcoming", "add", "done", "list", "projects", "labels", "filters",
        ],
    ),
    (
        "lumen",
        &[
            "status",
            "init",
            "reload",
            "import-history",
            "dedup-history",
        ],
    ),
    (
        "tailscale",
        &[
            "status", "up", "down", "ip", "ping", "netcheck", "ssh", "funnel", "serve", "logout",
        ],
    ),
    (
        "netbird",
        &["status", "up", "down", "login", "ssh", "version"],
    ),
    ("ip", &["addr", "route", "link", "neigh", "rule", "netns"]),
    (
        "nmcli",
        &["device", "connection", "general", "radio", "networking"],
    ),
    (
        "omarchy",
        &[
            "refresh", "update", "theme", "font", "pkg", "dev", "agent", "shell", "version",
        ],
    ),
];

const FLUX_SUSPEND_RESOURCES: &[&str] = &[
    "kustomization",
    "helmrelease",
    "source",
    "alert",
    "alert-provider",
    "artifact",
    "image",
    "receiver",
];

const FLUX_CRUD_RESOURCES: &[&str] = &[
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
];

const KUBECTL_RESOURCES: &[&str] = &[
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
];

const DOCKER_NET_VOL: &[&str] = &["ls", "inspect", "rm", "prune", "create"];
const TOFU_STATE: &[&str] = &["list", "show", "mv", "rm", "pull", "push"];
const TOFU_WORKSPACE: &[&str] = &["list", "select", "new", "delete", "show"];
const GT_TRACKER: &[&str] = &["list", "view", "create", "edit", "close", "comment"];

const NESTED_SUBCOMMAND_TABLE: &[(&[&str], &[&str], &[&str])] = &[
    (&["flux"], &["resume", "suspend"], FLUX_SUSPEND_RESOURCES),
    (
        &["flux"],
        &["reconcile", "get", "create", "delete", "export"],
        FLUX_CRUD_RESOURCES,
    ),
    (&["flux"], &["diff"], &["kustomization", "artifact"]),
    (
        &["kubectl"],
        &[
            "get", "describe", "delete", "edit", "patch", "label", "annotate",
        ],
        KUBECTL_RESOURCES,
    ),
    (
        &["kubectl"],
        &["rollout"],
        &["status", "restart", "history", "undo", "pause", "resume"],
    ),
    (
        &["kubectl"],
        &["config"],
        &[
            "use-context",
            "get-contexts",
            "current-context",
            "view",
            "set-context",
            "delete-context",
        ],
    ),
    (&["kubectl"], &["top"], &["pods", "nodes"]),
    (&["kubectl"], &["auth"], &["can-i", "whoami", "reconcile"]),
    (
        &["docker"],
        &["compose"],
        &[
            "up", "down", "ps", "logs", "build", "restart", "exec", "pull", "stop", "start", "run",
            "config", "top", "images",
        ],
    ),
    (&["docker"], &["system"], &["prune", "df", "info", "events"]),
    (&["docker"], &["network", "volume"], DOCKER_NET_VOL),
    (
        &["docker"],
        &["buildx"],
        &["build", "bake", "ls", "inspect", "create", "use", "rm"],
    ),
    (
        &["gh"],
        &["pr"],
        &[
            "list", "view", "create", "checkout", "merge", "checks", "diff", "review", "edit",
            "close", "reopen", "status",
        ],
    ),
    (
        &["gh"],
        &["issue"],
        &[
            "list", "view", "create", "edit", "close", "reopen", "comment", "status",
        ],
    ),
    (
        &["gh"],
        &["repo"],
        &[
            "view", "clone", "create", "edit", "list", "fork", "sync", "delete",
        ],
    ),
    (
        &["gh"],
        &["run"],
        &["list", "view", "watch", "rerun", "cancel", "download"],
    ),
    (
        &["gh"],
        &["release"],
        &["list", "view", "create", "delete", "download", "upload"],
    ),
    (
        &["gh"],
        &["auth"],
        &["status", "login", "logout", "refresh", "token"],
    ),
    (
        &["git"],
        &["worktree"],
        &["list", "add", "remove", "prune", "move", "lock", "unlock"],
    ),
    (
        &["git"],
        &["stash"],
        &["push", "pop", "apply", "list", "show", "drop", "clear"],
    ),
    (
        &["git"],
        &["remote"],
        &["add", "remove", "rename", "set-url", "show", "prune"],
    ),
    (
        &["git"],
        &["submodule"],
        &["update", "status", "init", "sync", "add", "foreach"],
    ),
    (
        &["helm"],
        &["repo"],
        &["add", "update", "list", "remove", "index"],
    ),
    (&["helm"], &["dependency"], &["update", "build", "list"]),
    (&["tofu", "terraform"], &["state"], TOFU_STATE),
    (&["tofu", "terraform"], &["workspace"], TOFU_WORKSPACE),
    (&["cargo"], &["nextest"], &["run", "list"]),
    (&["dot"], &["profile"], &["list", "show", "use"]),
    (&["dot"], &["agent"], &["link", "unlink", "status", "list"]),
    (
        &["wto"],
        &["claim"],
        &["status", "list", "add", "rm", "clear"],
    ),
    (&["gt"], &["issue", "pr"], GT_TRACKER),
    (&["aws"], &["s3"], &["ls", "cp", "sync", "rm", "mb", "rb"]),
    (&["aws"], &["sts"], &["get-caller-identity", "assume-role"]),
    (
        &["aws"],
        &["eks"],
        &["update-kubeconfig", "list-clusters", "describe-cluster"],
    ),
    (&["aws"], &["sso"], &["login", "logout"]),
];

/// Return built-in subcommands for `cmd` (already resolved past any shell alias), if known.
pub fn builtin_subcommands(cmd: &str) -> &'static [&'static str] {
    SUBCOMMAND_TABLE
        .iter()
        .find_map(|&(name, subs)| (name == cmd).then_some(subs))
        .unwrap_or(&[])
}

/// Return built-in second-level subcommands / resource types for `(cmd, sub)`, if known.
pub fn builtin_nested_subcommands(cmd: &str, sub: &str) -> &'static [&'static str] {
    NESTED_SUBCOMMAND_TABLE
        .iter()
        .find_map(|&(cmds, subs, nested)| {
            (cmds.contains(&cmd) && subs.contains(&sub)).then_some(nested)
        })
        .unwrap_or(&[])
}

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
