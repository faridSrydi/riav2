/// Parsed userbot command matching per-client custom prefixes (e.g. `.copy`, `!joinvc`, or non-prefix `ping`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand {
    pub prefix: String,
    pub name: String,
    pub args_raw: String,
    pub args: Vec<String>,
}

/// Format a user's prefix list for display (`""` renders as `"None"`).
pub fn format_prefixes_display(prefixes: &[String]) -> String {
    if prefixes.is_empty() {
        return ". - ! ^".to_string();
    }
    prefixes
        .iter()
        .map(|p| if p.is_empty() { "None" } else { p.as_str() })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Validate and normalize user-provided prefix tokens.
/// Supports `none` / `no` / `kosong` / `off` (stored as `""` for non-prefix mode)
/// and up to 5 symbol prefixes (1–2 non-alphanumeric characters each, e.g. `. - ! ^ /`).
pub fn parse_and_validate_prefixes(tokens: &[&str]) -> Result<Vec<String>, &'static str> {
    if tokens.is_empty() || tokens.len() > 5 {
        return Err("Berikan 1 sampai 5 prefix (contoh: <code>. - ! ^</code> atau <code>none</code>).");
    }
    let mut out: Vec<String> = Vec::with_capacity(tokens.len());
    for raw in tokens {
        let p = raw.trim();
        let normalized = if p.eq_ignore_ascii_case("none")
            || p.eq_ignore_ascii_case("no")
            || p.eq_ignore_ascii_case("kosong")
            || p.eq_ignore_ascii_case("off")
        {
            String::new()
        } else {
            let char_count = p.chars().count();
            if char_count == 0 || char_count > 2 || p.chars().all(|c| c.is_alphanumeric()) {
                return Err(
                    "Setiap prefix harus berupa 1–2 karakter simbol (contoh: <code>. - ! ^ /</code>) atau <code>none</code> untuk tanpa prefix.",
                );
            }
            p.to_string()
        };
        if !out.contains(&normalized) {
            out.push(normalized);
        }
    }
    Ok(out)
}

/// Match `text` against a user's configured prefix list (replaces v1's `anjay` filter).
/// Supports non-prefix mode (`""` in `prefixes`) safely by matching only registered commands.
pub fn parse_command(text: &str, prefixes: &[String], my_username: Option<&str>) -> Option<ParsedCommand> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut allow_no_prefix = false;

    // 1. Try explicit symbol prefixes first
    for prefix in prefixes {
        if prefix.is_empty() {
            allow_no_prefix = true;
            continue;
        }
        if !trimmed.starts_with(prefix.as_str()) {
            continue;
        }
        let rest = trimmed[prefix.len()..].trim_start();
        if rest.is_empty() {
            continue;
        }
        if let Some(parsed) = extract_cmd_from_rest(prefix, rest, my_username) {
            return Some(parsed);
        }
    }

    // 2. Non-prefix (`none`) mode: only match if the first word is a known userbot command!
    if allow_no_prefix {
        if let Some(parsed) = extract_cmd_from_rest("", trimmed, my_username) {
            if crate::plugins::is_known_command(&parsed.name) {
                return Some(parsed);
            }
        }
    }

    None
}

fn extract_cmd_from_rest(prefix: &str, rest: &str, my_username: Option<&str>) -> Option<ParsedCommand> {
    let mut split = rest.splitn(2, char::is_whitespace);
    let head = split.next()?;
    let args_raw = split.next().unwrap_or("").trim().to_string();

    // Strip optional `@username` suffix on command token
    let cmd_name = if let Some((base, target)) = head.split_once('@') {
        if let Some(me) = my_username {
            if !target.eq_ignore_ascii_case(me) {
                return None;
            }
        }
        base
    } else {
        head
    };

    if cmd_name.is_empty() {
        return None;
    }

    let args = args_raw
        .split_whitespace()
        .map(|s| s.to_string())
        .collect();

    Some(ParsedCommand {
        prefix: prefix.to_string(),
        name: cmd_name.to_ascii_lowercase(),
        args_raw,
        args,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_custom_prefixes_and_args() {
        let prefixes = vec![".".into(), "!".into(), "-".into()];
        let cmd = parse_command(".copy https://t.me/c/12345/67", &prefixes, Some("myuser"))
            .expect("should parse");
        assert_eq!(cmd.prefix, ".");
        assert_eq!(cmd.name, "copy");
        assert_eq!(cmd.args_raw, "https://t.me/c/12345/67");
        assert_eq!(cmd.args, vec!["https://t.me/c/12345/67"]);
    }

    #[test]
    fn respects_username_mentions_and_ignores_plain_text() {
        let prefixes = vec![".".into()];
        assert!(parse_command("hello world", &prefixes, None).is_none());
        assert!(parse_command(".ping@otherbot", &prefixes, Some("mybot")).is_none());
        let ok = parse_command(".PING@mybot", &prefixes, Some("mybot")).unwrap();
        assert_eq!(ok.name, "ping");
    }

    #[test]
    fn supports_none_non_prefix_mode_safely() {
        let prefs = parse_and_validate_prefixes(&["none"]).expect("valid none prefix");
        assert_eq!(prefs, vec!["".to_string()]);
        assert_eq!(format_prefixes_display(&prefs), "None");

        // Known commands execute without prefix
        let ping = parse_command("ping", &prefs, None).expect("ping matches");
        assert_eq!(ping.prefix, "");
        assert_eq!(ping.name, "ping");

        let setpref = parse_command("setprefix . !", &prefs, None).expect("setprefix matches");
        assert_eq!(setpref.name, "setprefix");
        assert_eq!(setpref.args, vec![".", "!"]);

        // Normal chat messages do NOT match as commands
        assert!(parse_command("halo bro apa kabar", &prefs, None).is_none());
        assert!(parse_command("*myanim", &prefs, None).is_none());
    }

    #[test]
    fn validates_mixed_none_and_symbol_prefixes() {
        let prefs = parse_and_validate_prefixes(&["none", ".", "none"]).expect("valid mixed");
        assert_eq!(prefs, vec!["".to_string(), ".".to_string()]);
        assert_eq!(format_prefixes_display(&prefs), "None .");
        assert!(parse_and_validate_prefixes(&["abc"]).is_err());
    }
}
