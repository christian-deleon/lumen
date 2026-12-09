//! Safe Bash builtin subcommand handlers: `init`, `reload`, `status`, `doctor`, `config`, `import-history`, `dedup-history`.

use std::collections::HashMap;
use std::ffi::c_int;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

use crate::config::schema::{
    find_missing_options, format_config_diff, render_default_config, sync_config_toml,
};
use crate::config::{LumosConfig, default_config_path, read_bounded_regular_file};
use crate::fs_util::{
    atomic_write_config_preserving_symlink, atomic_write_private_state, should_persist_state,
};
use crate::history::{HistoryStore, dedup_history_file, default_history_path};
use crate::stats::{StatsStore, default_stats_path};

use super::keys::{
    on_accept_line, on_end_or_accept, on_expand_line, on_forward_or_accept,
    on_forward_word_or_accept, on_fuzzy_next, on_fuzzy_prev, on_history_down, on_history_up,
    on_toggle_sudo,
};
use super::pickers::{on_display_matches, on_history_picker, on_subcommand_tree};
use super::redisplay::on_redisplay;
use super::state::{
    RuntimeState, effective_config, lock_state, refresh_caches, reload_config, set_attached,
    spawn_catalog_cache_load,
};
use super::symbols::{
    EXECUTION_FAILURE, EXECUTION_SUCCESS, Symbols, is_effective_root, is_interactive_tty,
    no_color_enabled, pin_self_dso, shell_var, symbols, term_is_dumb,
};

pub(super) fn dispatch_subcommand(args: &[String]) -> c_int {
    match args.first().map(String::as_str) {
        None | Some("init") => cmd_init(),
        Some("reload") => cmd_reload(),
        Some("status") => cmd_status(),
        Some("doctor") => cmd_doctor(),
        Some("config") => cmd_config(args.get(1).map(String::as_str)),
        Some("import-history") => cmd_import_history(args.get(1).map(String::as_str)),
        Some("dedup-history") => cmd_dedup_history(args.get(1).map(String::as_str)),
        Some(other) => {
            eprintln!(
                "lumos: unknown subcommand '{other}' (expected: init, reload, status, doctor, config, import-history, dedup-history)"
            );
            EXECUTION_FAILURE
        }
    }
}

fn cmd_init() -> c_int {
    if term_is_dumb() || !is_interactive_tty() {
        return EXECUTION_SUCCESS;
    }
    let Some(sym) = symbols() else {
        return EXECUTION_FAILURE;
    };

    let mut st = lock_state();
    reload_config(&mut st, true);
    let cfg = effective_config(&st);

    sym.ensure_readline_initialized();
    pin_self_dso();
    sym.install_hooks(on_redisplay, on_display_matches);
    bind_readline_keys(sym, &cfg);

    refresh_caches(sym, &mut st, true);
    init_stats_and_history(sym, &mut st, &cfg);
    spawn_catalog_cache_load(&st);

    st.attached = true;
    set_attached(true);
    EXECUTION_SUCCESS
}

pub(super) fn unload_lumos() {
    set_attached(false);
    let Some(sym) = symbols() else {
        return;
    };
    sym.uninstall_hooks();
    restore_readline_keys(sym);
    let mut st = lock_state();
    st.clear_suggestions();
    st.attached = false;
}

fn bind_readline_keys(sym: &Symbols, cfg: &LumosConfig) {
    // Bind full interactive keyset across Emacs and Vi insert keymaps so `set -o vi`
    // before or after `lumos init` works seamlessly.
    for map in [c"emacs", c"vi-insert"] {
        for seq in [c"\x1b[C", c"\x1bOC", c"\x06"] {
            sym.bind_keyseq_in_map(map, seq, on_forward_or_accept);
        }
        for seq in [c"\x1b[F", c"\x1bOF", c"\x1b[4~"] {
            sym.bind_keyseq_in_map(map, seq, on_end_or_accept);
        }
        for seq in [c"\x1bf", c"\x1b[1;3C", c"\x1b[1;5C"] {
            sym.bind_keyseq_in_map(map, seq, on_forward_word_or_accept);
        }
        for seq in [c"\x1b[A", c"\x1bOA"] {
            sym.bind_keyseq_in_map(map, seq, on_history_up);
        }
        for seq in [c"\x1b[B", c"\x1bOB"] {
            sym.bind_keyseq_in_map(map, seq, on_history_down);
        }
        sym.bind_keyseq_in_map(map, c"\x1bs", on_toggle_sudo);
        sym.bind_keyseq_in_map(map, c"\x1be", on_expand_line);
        sym.bind_keyseq_in_map(map, c"\x1bn", on_fuzzy_next);
        sym.bind_keyseq_in_map(map, c"\x1bp", on_fuzzy_prev);

        if cfg.features.history_picker {
            sym.bind_keyseq_in_map(map, c"\x12", on_history_picker);
        }
        sym.bind_keyseq_in_map(map, c"\x1b[Z", on_subcommand_tree);
        if cfg.features.tab_picker {
            // Use standard `complete` (not `menu-complete`, which caches cycle state across Tabs).
            sym.bind_keyseq_in_map(map, c"\t", sym.rl_complete);
        }
        for seq in [c"\r", c"\n"] {
            sym.bind_keyseq_in_map(map, seq, on_accept_line);
        }
    }

    // Bind non-conflicting hooks in Vi command (normal) mode so Enter clears ghost text,
    // runs expansions, and records history/stats, and Ctrl+R / arrows / Shift+Tab work there too.
    let vi_cmd = c"vi-command";
    for seq in [c"\r", c"\n"] {
        sym.bind_keyseq_in_map(vi_cmd, seq, on_accept_line);
    }
    for seq in [c"\x1b[A", c"\x1bOA"] {
        sym.bind_keyseq_in_map(vi_cmd, seq, on_history_up);
    }
    for seq in [c"\x1b[B", c"\x1bOB"] {
        sym.bind_keyseq_in_map(vi_cmd, seq, on_history_down);
    }
    if cfg.features.history_picker {
        sym.bind_keyseq_in_map(vi_cmd, c"\x12", on_history_picker);
    }
    sym.bind_keyseq_in_map(vi_cmd, c"\x1b[Z", on_subcommand_tree);
    sym.bind_keyseq_in_map(vi_cmd, c"\x1bs", on_toggle_sudo);
    sym.bind_keyseq_in_map(vi_cmd, c"\x1be", on_expand_line);
}

fn restore_readline_keys(sym: &Symbols) {
    for map in [c"emacs", c"vi-insert"] {
        for seq in [c"\x1b[C", c"\x1bOC", c"\x06"] {
            sym.bind_keyseq_in_map(map, seq, sym.rl_forward_char);
        }
        for seq in [c"\x1b[F", c"\x1bOF", c"\x1b[4~"] {
            sym.bind_keyseq_in_map(map, seq, sym.rl_end_of_line);
        }
        for seq in [c"\x1bf", c"\x1b[1;3C", c"\x1b[1;5C"] {
            sym.bind_keyseq_in_map(map, seq, sym.rl_forward_word);
        }
        for seq in [c"\x1b[A", c"\x1bOA"] {
            sym.bind_keyseq_in_map(map, seq, sym.rl_get_previous_history);
        }
        for seq in [c"\x1b[B", c"\x1bOB"] {
            sym.bind_keyseq_in_map(map, seq, sym.rl_get_next_history);
        }
        if let Some(rev) = sym.rl_reverse_search_history {
            sym.bind_keyseq_in_map(map, c"\x12", rev);
        }
        for seq in [c"\r", c"\n"] {
            sym.bind_keyseq_in_map(map, seq, sym.rl_newline);
        }
    }
    let vi_cmd = c"vi-command";
    for seq in [c"\r", c"\n"] {
        sym.bind_keyseq_in_map(vi_cmd, seq, sym.rl_newline);
    }
    for seq in [c"\x1b[A", c"\x1bOA"] {
        sym.bind_keyseq_in_map(vi_cmd, seq, sym.rl_get_previous_history);
    }
    for seq in [c"\x1b[B", c"\x1bOB"] {
        sym.bind_keyseq_in_map(vi_cmd, seq, sym.rl_get_next_history);
    }
    if let Some(rev) = sym.rl_reverse_search_history {
        sym.bind_keyseq_in_map(vi_cmd, c"\x12", rev);
    }
}

#[allow(clippy::too_many_lines)]
fn init_stats_and_history(sym: &Symbols, st: &mut RuntimeState, cfg: &LumosConfig) {
    let lumos_state_dir = shell_var(c"LUMOS_STATE_DIR");
    let xdg_state_home = shell_var(c"XDG_STATE_HOME");
    let home = shell_var(c"HOME");

    let is_root = is_effective_root();
    let stats_path = default_stats_path(
        lumos_state_dir.as_deref(),
        xdg_state_home.as_deref(),
        home.as_deref(),
    );
    if let Some(ref path) = stats_path {
        st.stats = StatsStore::load_file(path);
    }
    st.stats_path = stats_path.filter(|p| {
        p.parent()
            .is_some_and(|dir| should_persist_state(dir, is_root))
    });
    st.stats_seeded = st.stats.total_entries() > 0;

    let history_path = default_history_path(
        lumos_state_dir.as_deref(),
        xdg_state_home.as_deref(),
        home.as_deref(),
    );
    let can_persist_history = history_path
        .as_deref()
        .and_then(std::path::Path::parent)
        .is_some_and(|dir| should_persist_state(dir, is_root));
    st.history_path = if can_persist_history {
        history_path.clone()
    } else {
        None
    };

    let histfile_path = shell_var(c"HISTFILE").map(PathBuf::from).or_else(|| {
        home.as_deref()
            .map(|h| PathBuf::from(h).join(".bash_history"))
    });
    let histcontrol = shell_var(c"HISTCONTROL").unwrap_or_default();
    let histignore = shell_var(c"HISTIGNORE").unwrap_or_default();

    if cfg.history.enabled
        && let Some(hpath) = history_path
    {
        if hpath.exists() {
            st.history = HistoryStore::load_or_init(&hpath);
        } else {
            let mut imported = HistoryStore::new();
            if let Some(ref hf) = histfile_path
                && let Ok(bytes) = fs::read(hf)
            {
                let raw = String::from_utf8_lossy(&bytes);
                imported.import_bash_history_with_control(
                    &raw,
                    &st.aliases_map,
                    cfg,
                    &histcontrol,
                    &histignore,
                );
            }
            let mem_hist = sym.collect_history_with_timestamps();
            if !mem_hist.is_empty() {
                let mut buf = String::new();
                for (line, ts_opt) in mem_hist {
                    if let Some(ts) = ts_opt {
                        let _ = writeln!(buf, "#{ts}");
                    }
                    buf.push_str(&line);
                    buf.push('\n');
                }
                imported.import_bash_history_with_control(
                    &buf,
                    &st.aliases_map,
                    cfg,
                    &histcontrol,
                    &histignore,
                );
            }
            if can_persist_history {
                let _ = imported.compact_to_file(&hpath, cfg.history.max_entries);
            }
            st.history = imported;
        }
        if can_persist_history && cfg.history.expand_historical {
            let fp = expansion_fingerprint(&st.aliases_map, cfg);
            let fp_path = hpath.parent().map(|p| p.join("expand.fp"));
            let unchanged = fp_path
                .as_deref()
                .and_then(|p| fs::read_to_string(p).ok())
                .is_some_and(|raw| raw.trim() == fp);
            if !unchanged {
                let aliases_snapshot = st.aliases_map.clone();
                if st
                    .history
                    .expand_all(Some(&hpath), &aliases_snapshot, cfg)
                    .is_ok()
                    && let Some(ref p) = fp_path
                {
                    let _ = atomic_write_private_state(p, format!("{fp}\n").as_bytes(), "fp");
                }
            }
        }
        st.invalidate_history_cache();
    }

    if cfg.history.dedup_bash_histfile
        && let Some(ref hf) = histfile_path
    {
        let _ = dedup_history_file(hf, &histignore, false);
    }
}

fn expansion_fingerprint(aliases: &HashMap<String, String>, cfg: &LumosConfig) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    };
    feed(&[
        u8::from(cfg.alias_expand.enabled),
        u8::from(cfg.alias_expand.skip_self_wrapping),
        u8::from(cfg.dot_expand.enabled),
    ]);
    let mut ignore_sorted: Vec<&str> = cfg.alias_expand.ignore.iter().map(String::as_str).collect();
    ignore_sorted.sort_unstable();
    for item in ignore_sorted {
        feed(item.as_bytes());
    }
    let mut abbrs: Vec<(&str, &str)> = cfg
        .abbreviations
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    abbrs.sort_unstable();
    for (k, v) in abbrs {
        feed(k.as_bytes());
        feed(v.as_bytes());
    }
    let mut alias_pairs: Vec<(&str, &str)> = aliases
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    alias_pairs.sort_unstable();
    for (k, v) in alias_pairs {
        feed(k.as_bytes());
        feed(v.as_bytes());
    }
    format!("{hash:016x}")
}

fn cmd_reload() -> c_int {
    let mut st = lock_state();
    reload_config(&mut st, true);
    if let Some(sym) = symbols() {
        refresh_caches(sym, &mut st, true);
    }
    let cfg = effective_config(&st);
    if cfg.history.enabled
        && cfg.history.expand_historical
        && let Some(hpath) = st.history_path.clone()
    {
        let aliases_snapshot = st.aliases_map.clone();
        let _ = st.history.sync_from_disk(&hpath);
        let _ = st.history.expand_all(Some(&hpath), &aliases_snapshot, &cfg);
        st.invalidate_history_cache();
    }
    EXECUTION_SUCCESS
}

fn cmd_status() -> c_int {
    let (attached, stats_count, history_count, cfg, cfg_path) = {
        let mut st = lock_state();
        reload_config(&mut st, false);
        let cfg = effective_config(&st);
        if cfg.history.enabled
            && let Some(hpath) = st.history_path.clone()
        {
            let _ = st.history.sync_from_disk(&hpath);
        }
        let path_str = st
            .config_path
            .as_ref()
            .filter(|p| p.exists())
            .map_or_else(|| "default".to_string(), |p| p.display().to_string());
        (
            st.attached,
            st.stats.total_entries(),
            st.history.len(),
            cfg,
            path_str,
        )
    };
    let sym_ok = symbols().is_some();
    println!(
        "lumos {} (symbols={}, attached={}, config={}, ghost={}, fuzzy={}, history_picker={}, history={}, frecency={}, stats={}, highlight={}, tab_picker={}, subcommand_tree={}, alias_tip={}, alias_expand={}, alias_preview={}, dot_expand={}, abbrs={})",
        env!("CARGO_PKG_VERSION"),
        sym_ok,
        attached,
        cfg_path,
        cfg.features.suggest,
        cfg.features.fuzzy_suggest,
        cfg.features.history_picker,
        history_count,
        cfg.features.frecency,
        stats_count,
        cfg.features.highlight,
        cfg.features.tab_picker,
        cfg.features.subcommand_tree,
        cfg.features.alias_remind,
        cfg.alias_expand.enabled,
        cfg.alias_expand.preview,
        cfg.dot_expand.enabled,
        cfg.abbreviations.len(),
    );
    EXECUTION_SUCCESS
}

fn cmd_doctor() -> c_int {
    let bash_ver = shell_var(c"BASH_VERSION").unwrap_or_else(|| "unknown".to_string());
    let term = shell_var(c"TERM").unwrap_or_else(|| "unset".to_string());
    let no_color = no_color_enabled();
    let tty = is_interactive_tty();
    let sym_opt = symbols();
    let rl_ver = sym_opt
        .and_then(Symbols::readline_version)
        .unwrap_or_else(|| "unknown".to_string());
    let hook_ok = sym_opt.is_some_and(|s| s.is_redisplay_hook_active(on_redisplay));

    let (attached, cfg_path_opt, hist_path, stats_path, theme_info) = {
        let mut st = lock_state();
        reload_config(&mut st, false);
        let cfg = effective_config(&st);
        let theme_info = match (&st.omarchy_theme_path, &st.omarchy_theme_mode) {
            (Some(p), Some(m)) => format!("{:?} (omarchy {m}: {})", cfg.theme, p.display()),
            (Some(p), None) => format!("{:?} (omarchy: {})", cfg.theme, p.display()),
            (None, _) => format!("{:?} (ansi defaults)", cfg.theme),
        };
        (
            st.attached,
            st.config_path.clone(),
            st.history_path
                .as_ref()
                .map_or_else(|| "none".to_string(), |p| p.display().to_string()),
            st.stats_path
                .as_ref()
                .map_or_else(|| "none".to_string(), |p| p.display().to_string()),
            theme_info,
        )
    };
    let cfg_path = cfg_path_opt
        .as_ref()
        .map_or_else(|| "none".to_string(), |p| p.display().to_string());

    println!("lumos doctor ({})", env!("CARGO_PKG_VERSION"));
    println!("  bash:            {bash_ver}");
    println!("  readline:        {rl_ver}");
    println!("  term:            {term} (tty={tty}, no_color={no_color})");
    println!("  theme:           {theme_info}");
    println!("  symbols:         {}", sym_opt.is_some());
    println!("  attached:        {attached} (redisplay_hook_intact={hook_ok})");
    println!("  config:          {cfg_path}");
    if let Some(ref path) = cfg_path_opt
        && path.exists()
        && let Some(raw) = read_bounded_regular_file(path, 1024 * 1024)
    {
        match find_missing_options(&raw) {
            Ok(missing) if !missing.is_empty() => {
                println!(
                    "  config_updates:  {} option(s) not in config.toml (run 'lumos config diff' or 'lumos config sync')",
                    missing.len()
                );
            }
            Err(err) => {
                println!("  config_warning:  {err}");
            }
            Ok(_) => {}
        }
    }
    println!("  history_store:   {hist_path}");
    println!("  stats_store:     {stats_path}");
    if attached && !hook_ok {
        println!(
            "  warning:         rl_redisplay_function was overwritten after `lumos init` (load Lumos at the end of ~/.bashrc)"
        );
    }
    EXECUTION_SUCCESS
}

fn resolve_config_path() -> Option<PathBuf> {
    let lumos_config = shell_var(c"LUMOS_CONFIG");
    let xdg_config_home = shell_var(c"XDG_CONFIG_HOME");
    let home = shell_var(c"HOME");
    default_config_path(
        lumos_config.as_deref(),
        xdg_config_home.as_deref(),
        home.as_deref(),
    )
}

fn cmd_config(action: Option<&str>) -> c_int {
    match action {
        Some("default") => {
            print!("{}", render_default_config());
            EXECUTION_SUCCESS
        }
        Some("diff") => cmd_config_diff(),
        Some("sync") => cmd_config_sync(),
        None | Some("help" | "-h" | "--help") => {
            println!("usage: lumos config <default|diff|sync>");
            EXECUTION_SUCCESS
        }
        Some(other) => {
            eprintln!("lumos: unknown config subcommand '{other}' (expected: default, diff, sync)");
            EXECUTION_FAILURE
        }
    }
}

fn cmd_config_diff() -> c_int {
    let Some(path) = resolve_config_path() else {
        eprintln!("lumos: could not resolve config.toml path");
        return EXECUTION_FAILURE;
    };
    if !path.exists() {
        println!(
            "lumos: no config file at {} (using all defaults)",
            path.display()
        );
        println!(
            "run 'lumos config default' to view defaults or 'lumos config sync' to create one"
        );
        return EXECUTION_SUCCESS;
    }
    let Some(raw) = read_bounded_regular_file(&path, 1024 * 1024) else {
        eprintln!("lumos: could not read {}", path.display());
        return EXECUTION_FAILURE;
    };
    match find_missing_options(&raw) {
        Ok(missing) if missing.is_empty() => {
            println!("lumos: config is up to date ({})", path.display());
            EXECUTION_SUCCESS
        }
        Ok(missing) => {
            println!(
                "lumos: {} option(s) not in {}:",
                missing.len(),
                path.display()
            );
            print!("{}", format_config_diff(&missing));
            EXECUTION_SUCCESS
        }
        Err(err) => {
            eprintln!("lumos: {}: {err}", path.display());
            EXECUTION_FAILURE
        }
    }
}

fn cmd_config_sync() -> c_int {
    let Some(path) = resolve_config_path() else {
        eprintln!("lumos: could not resolve config.toml path");
        return EXECUTION_FAILURE;
    };
    if path.exists() {
        let Some(raw) = read_bounded_regular_file(&path, 1024 * 1024) else {
            eprintln!("lumos: could not read {}", path.display());
            return EXECUTION_FAILURE;
        };
        let res = match sync_config_toml(&raw) {
            Ok(res) => res,
            Err(err) => {
                eprintln!("lumos: {}: {err}", path.display());
                return EXECUTION_FAILURE;
            }
        };
        if res.added.is_empty() {
            println!("lumos: config is already up to date ({})", path.display());
            return EXECUTION_SUCCESS;
        }
        match atomic_write_config_preserving_symlink(&path, res.content.as_bytes(), "config-sync") {
            Ok(written) => {
                let mut st = lock_state();
                reload_config(&mut st, true);
                println!(
                    "lumos: added {} commented option(s) to {}",
                    res.added.len(),
                    written.display()
                );
                EXECUTION_SUCCESS
            }
            Err(err) => {
                eprintln!("lumos: could not write {}: {err}", path.display());
                EXECUTION_FAILURE
            }
        }
    } else {
        let content = render_default_config();
        match atomic_write_config_preserving_symlink(&path, content.as_bytes(), "config-sync") {
            Ok(written) => {
                let mut st = lock_state();
                reload_config(&mut st, true);
                println!(
                    "lumos: created {} with commented defaults",
                    written.display()
                );
                EXECUTION_SUCCESS
            }
            Err(err) => {
                eprintln!("lumos: could not write {}: {err}", path.display());
                EXECUTION_FAILURE
            }
        }
    }
}

fn cmd_import_history(explicit_path: Option<&str>) -> c_int {
    let Some(sym) = symbols() else {
        return EXECUTION_FAILURE;
    };
    let home = shell_var(c"HOME");
    let source_path = explicit_path
        .map(PathBuf::from)
        .or_else(|| shell_var(c"HISTFILE").map(PathBuf::from))
        .or_else(|| {
            home.as_deref()
                .map(|h| PathBuf::from(h).join(".bash_history"))
        });
    let Some(src) = source_path else {
        eprintln!("lumos: could not resolve source history path");
        return EXECUTION_FAILURE;
    };
    let Ok(bytes) = fs::read(&src) else {
        eprintln!("lumos: could not read {}", src.display());
        return EXECUTION_FAILURE;
    };
    let raw = String::from_utf8_lossy(&bytes);
    let histcontrol = shell_var(c"HISTCONTROL").unwrap_or_default();
    let histignore = shell_var(c"HISTIGNORE").unwrap_or_default();
    let live_aliases = sym.collect_aliases_map();
    let is_root = is_effective_root();

    let (added, total) = {
        let mut st = lock_state();
        reload_config(&mut st, false);
        let cfg = effective_config(&st);
        if st.history_path.is_none() {
            let lumos_state_dir = shell_var(c"LUMOS_STATE_DIR");
            let xdg_state_home = shell_var(c"XDG_STATE_HOME");
            st.history_path = default_history_path(
                lumos_state_dir.as_deref(),
                xdg_state_home.as_deref(),
                home.as_deref(),
            )
            .filter(|p| {
                p.parent()
                    .is_some_and(|dir| should_persist_state(dir, is_root))
            });
        }
        let Some(hpath) = st.history_path.clone() else {
            eprintln!("lumos: refusing to persist history store in current state directory");
            return EXECUTION_FAILURE;
        };
        let _ = st.history.sync_from_disk(&hpath);
        let added = st.history.import_bash_history_with_control(
            &raw,
            &live_aliases,
            &cfg,
            &histcontrol,
            &histignore,
        );
        if cfg.history.expand_historical {
            let _ = st.history.expand_all(None, &live_aliases, &cfg);
        }
        if let Err(err) = st.history.compact_to_file(&hpath, cfg.history.max_entries) {
            eprintln!("lumos: failed to write {}: {err}", hpath.display());
            return EXECUTION_FAILURE;
        }
        st.invalidate_history_cache();
        (added, st.history.len())
    };
    println!(
        "lumos: imported {added} new entries from {} ({total} total in history store)",
        src.display()
    );
    EXECUTION_SUCCESS
}

fn cmd_dedup_history(explicit_path: Option<&str>) -> c_int {
    let path = explicit_path
        .map(PathBuf::from)
        .or_else(|| shell_var(c"HISTFILE").map(PathBuf::from))
        .or_else(|| shell_var(c"HOME").map(|h| PathBuf::from(h).join(".bash_history")));
    let Some(hist_path) = path else {
        return EXECUTION_SUCCESS;
    };
    let histignore = shell_var(c"HISTIGNORE").unwrap_or_default();
    let force = explicit_path.is_some();
    match dedup_history_file(&hist_path, &histignore, force) {
        Ok(_) => EXECUTION_SUCCESS,
        Err(_) => EXECUTION_FAILURE,
    }
}
