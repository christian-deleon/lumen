//! History hygiene: trailing-whitespace cleanup, `HISTCONTROL`/`HISTIGNORE` filtering,
//! and literal-secret detection.

use super::bash_histfile::{glob_matches, parse_histignore};

/// Trim trailing unescaped spaces and tabs while preserving leading whitespace (so
/// `HISTCONTROL=ignorespace` still works) and backslash-escaped trailing spaces.
pub fn trim_trailing_unescaped_whitespace(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut end = bytes.len();
    while end > 0 && matches!(bytes[end - 1], b' ' | b'\t') {
        let mut backslashes = 0usize;
        let mut j = end - 1;
        while j > 0 && bytes[j - 1] == b'\\' {
            backslashes += 1;
            j -= 1;
        }
        if backslashes % 2 == 1 {
            break;
        }
        end -= 1;
    }
    &line[..end]
}

/// Return `true` when a command should be skipped based on `HISTCONTROL`, `HISTIGNORE`,
/// or `config.history.ignore` glob patterns.
pub fn should_ignore_history_line(
    raw_line: &str,
    cmd: &str,
    histcontrol: &str,
    histignore: &str,
    extra_ignore: &[String],
) -> bool {
    if raw_line.starts_with([' ', '\t'])
        && histcontrol
            .split(':')
            .any(|v| matches!(v, "ignorespace" | "ignoreboth"))
    {
        return true;
    }

    let trimmed_raw = raw_line.trim_end_matches([' ', '\t']);
    let trimmed_cmd = cmd.trim_end_matches([' ', '\t']);
    if trimmed_cmd.is_empty() {
        return true;
    }

    let mut patterns = parse_histignore(histignore);
    for pat in extra_ignore {
        patterns.extend(parse_histignore(pat));
    }

    patterns
        .iter()
        .any(|pat| glob_matches(pat, trimmed_cmd) || glob_matches(pat, trimmed_raw))
}

/// Detect high-confidence literal secrets (tokens, API keys, JWTs, auth headers, URL creds,
/// sensitive `KEY=literal` assignments, and CLI secret flags) without false positives on variable
/// references like `$TOKEN`.
pub fn contains_secret(line: &str) -> bool {
    if has_auth_header_literal(line) {
        return true;
    }
    let tokens: Vec<&str> = line
        .split_whitespace()
        .map(|t| t.trim_matches(|c| matches!(c, '\'' | '"' | ',' | ';' | ')' | '(')))
        .filter(|t| !t.is_empty())
        .collect();

    let mut is_mysql_cmd = false;
    let mut is_curl_cmd = false;

    for (idx, &cleaned) in tokens.iter().enumerate() {
        if has_known_token_prefix(cleaned)
            || is_jwt_token(cleaned)
            || has_url_inline_credentials(cleaned)
            || has_sensitive_assignment(cleaned)
        {
            return true;
        }
        let base = cleaned.rsplit('/').next().unwrap_or(cleaned);
        if matches!(base, "mysql" | "mariadb" | "mysqldump" | "mysqladmin") {
            is_mysql_cmd = true;
        } else if base == "curl" {
            is_curl_cmd = true;
        }
        if is_mysql_cmd
            && let Some(rest) = cleaned.strip_prefix("-p")
            && !cleaned.starts_with("--")
            && !rest.is_empty()
            && !rest.starts_with('$')
        {
            return true;
        }
        if is_curl_cmd
            && let Some(rest) = cleaned.strip_prefix("-u")
            && !rest.is_empty()
            && has_inline_user_pass(rest)
        {
            return true;
        }
        if let Some(&next) = tokens.get(idx + 1) {
            let lower = cleaned.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "--password"
                    | "--passwd"
                    | "--secret"
                    | "--token"
                    | "--api-key"
                    | "--apikey"
                    | "--access-key"
                    | "--client-secret"
                    | "--auth-token"
            ) && !next.starts_with('$')
                && !next.starts_with('-')
            {
                return true;
            }
            if matches!(lower.as_str(), "-u" | "--user") && has_inline_user_pass(next) {
                return true;
            }
        }
    }
    false
}

fn has_inline_user_pass(val: &str) -> bool {
    let Some((_, pass)) = val.split_once(':') else {
        return false;
    };
    !pass.is_empty() && !pass.starts_with('$')
}

fn has_auth_header_literal(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    for marker in [
        "authorization: bearer ",
        "authorization: basic ",
        "x-api-key:",
        "x-auth-token:",
        "api-key:",
    ] {
        if let Some(idx) = lower.find(marker) {
            let rest = line[idx + marker.len()..].trim_start();
            let val = rest
                .split(|c: char| c.is_whitespace() || matches!(c, '\'' | '"'))
                .next()
                .unwrap_or("");
            if !val.is_empty() && !val.starts_with('$') {
                return true;
            }
        }
    }
    false
}

fn has_known_token_prefix(token: &str) -> bool {
    const PREFIXES: [&str; 18] = [
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xapp-",
        "sk-ant-",
        "sk-proj-",
        "sk-live-",
        "sk_live_",
        "rk_live_",
        "sk_test_",
        "rk_test_",
    ];
    let candidate = token
        .rsplit_once('=')
        .map_or(token, |(_, v)| v.trim_matches(|c| matches!(c, '\'' | '"')));
    if PREFIXES
        .iter()
        .any(|p| candidate.starts_with(p) && candidate.len() > p.len() + 4)
    {
        return true;
    }

    if let Some(rest) = candidate.strip_prefix("sk-")
        && rest.len() >= 20
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return true;
    }

    if candidate.starts_with("AIza")
        && candidate.len() == 39
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return true;
    }

    (candidate.starts_with("AKIA") || candidate.starts_with("ASIA"))
        && candidate.len() == 20
        && candidate[4..]
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn is_jwt_token(token: &str) -> bool {
    let candidate = token
        .split_once('=')
        .map_or(token, |(_, v)| v.trim_matches(|c| matches!(c, '\'' | '"')));
    let mut parts = candidate.split('.');
    let (Some(p1), Some(p2), Some(p3), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    p1.starts_with("eyJ")
        && p2.starts_with("eyJ")
        && p1.len() >= 10
        && p2.len() >= 10
        && !p3.is_empty()
        && [p1, p2, p3].iter().all(|seg| {
            seg.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'='))
        })
}

fn has_url_inline_credentials(token: &str) -> bool {
    let Some((_, after_scheme)) = token.split_once("://") else {
        return false;
    };
    let authority = after_scheme.split('/').next().unwrap_or(after_scheme);
    let Some((userinfo, host)) = authority.rsplit_once('@') else {
        return false;
    };
    if host.is_empty() {
        return false;
    }
    let Some((_, pass)) = userinfo.split_once(':') else {
        return false;
    };
    !pass.is_empty() && !pass.starts_with('$')
}

fn has_sensitive_assignment(token: &str) -> bool {
    const SENSITIVE_KEYS: [&str; 10] = [
        "SECRET",
        "TOKEN",
        "PASSWORD",
        "PASSWD",
        "API_KEY",
        "APIKEY",
        "PRIVATE_KEY",
        "ACCESS_KEY",
        "PGPASSWORD",
        "MYSQL_PWD",
    ];
    let Some((raw_key, raw_val)) = token.split_once('=') else {
        return false;
    };
    let val = raw_val.trim_matches(|c| matches!(c, '\'' | '"'));
    if val.is_empty() || val.starts_with('$') {
        return false;
    }
    let key = raw_key
        .trim_start_matches('-')
        .to_ascii_uppercase()
        .replace('-', "_");
    SENSITIVE_KEYS.iter().any(|needle| key.contains(needle))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn trims_trailing_unescaped_whitespace_while_preserving_leading_and_escaped_spaces() {
        assert_eq!(
            trim_trailing_unescaped_whitespace("git status   \t"),
            "git status"
        );
        assert_eq!(
            trim_trailing_unescaped_whitespace("  secret cmd  "),
            "  secret cmd"
        );
        assert_eq!(
            trim_trailing_unescaped_whitespace(r"echo hello\ "),
            r"echo hello\ "
        );
        assert_eq!(
            trim_trailing_unescaped_whitespace(r"echo hello\\  "),
            r"echo hello\\"
        );
    }

    #[test]
    fn detects_real_secrets_without_false_positives_on_vars_or_normal_commands() {
        assert!(contains_secret(
            "AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY aws s3 ls"
        ));
        assert!(contains_secret(
            "curl -H 'Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig' https://api.example.com"
        ));
        assert!(contains_secret(
            "export GITHUB_TOKEN=ghp_1234567890abcdefghijklmnopqrstuvwx"
        ));
        assert!(contains_secret(
            "curl https://admin:s3cr3tpass@internal.example.com/api"
        ));
        assert!(contains_secret(
            "myapp --api-key=sk-proj-1234567890abcdefghijklmnop"
        ));
        assert!(contains_secret("PGPASSWORD=supersecret psql -U postgres"));

        assert!(!contains_secret("kubectl get secrets -n prod"));
        assert!(!contains_secret("git commit -m 'fix token refresh'"));
        assert!(!contains_secret("GITHUB_TOKEN=$MY_TOKEN gh pr list"));
        assert!(!contains_secret(
            "curl -H \"Authorization: Bearer $TOKEN\" https://api.example.com"
        ));
        assert!(!contains_secret("mkdir -p /tmp/foo && ssh -p 2222 host"));
    }

    #[test]
    fn detects_stripe_google_space_separated_flags_headers_and_mysql_passwords() {
        assert!(contains_secret(
            "curl -d key=sk_live_1234567890abcdefghij https://api.stripe.com"
        ));
        assert!(contains_secret("echo rk_live_1234567890abcdefghij"));
        assert!(contains_secret(
            "curl 'https://maps.googleapis.com/maps/api/js?key=AIzaSyA1234567890abcdefghijklmnopqrstuv'"
        ));
        assert!(contains_secret("app --password supersecret --user alice"));
        assert!(contains_secret("cli --token my_secret_token_value"));
        assert!(contains_secret("curl -u admin:s3cr3t https://example.com"));
        assert!(contains_secret(
            "curl -H 'X-API-Key: supersecretkey123' https://api.example.com"
        ));
        assert!(contains_secret("mysql -u root -ps3cr3t mydb"));

        assert!(!contains_secret("app --password $MY_PASS"));
        assert!(!contains_secret("curl -u admin https://example.com"));
        assert!(!contains_secret("mysql --port 3306 -u root mydb"));
    }
}
