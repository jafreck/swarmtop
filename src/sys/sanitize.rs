use std::path::Path;

use chrono::{DateTime, NaiveDateTime, Utc};
use unicode_width::UnicodeWidthChar;

/// Strips ANSI CSI (`\x1b[...]`), OSC (`\x1b]...\x07` / `\x1b\\`), bare ESC sequences,
/// all C0 control chars (`0x00..=0x1F`), DEL (`0x7F`), and C1 control chars (`0x80..=0x9F`).
/// Collapses whitespace into single spaces for safe single-line terminal rendering.
pub fn sanitize_terminal_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut last_was_space = false;

    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                // CSI: ESC [ ... final byte 0x40..=0x7E
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                // OSC: ESC ] ... BEL (\x07) or ST (ESC \)
                Some(']') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' {
                            break;
                        }
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                // DCS/PM/APC/SOS: ESC P / ^ / _ / X ... ST
                Some('P' | '^' | '_' | 'X') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                // 2-byte ESC sequence
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }

        let code = c as u32;
        if c == '\n' || c == '\r' || c == '\t' {
            if !out.is_empty() && !last_was_space {
                out.push(' ');
                last_was_space = true;
            }
            continue;
        }

        // Strip C0 (0x00..=0x1F), DEL (0x7F), C1 (0x80..=0x9F)
        if code <= 0x1F || code == 0x7F || (0x80..=0x9F).contains(&code) {
            continue;
        }

        if c.is_whitespace() {
            if !out.is_empty() && !last_was_space {
                out.push(' ');
                last_was_space = true;
            }
        } else {
            out.push(c);
            last_was_space = false;
        }
    }

    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Truncate a string cleanly on UTF-8 char boundaries up to `max_chars` characters.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

/// Truncate a string to fit within `max_cols` terminal display columns using `unicode-width`.
pub fn truncate_display_width(s: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    let mut total_w = 0usize;
    for ch in s.chars() {
        total_w += ch.width().unwrap_or(0);
    }
    if total_w <= max_cols {
        return s.to_string();
    }
    if max_cols == 1 {
        return "…".to_string();
    }
    let budget = max_cols - 1;
    let mut out = String::new();
    let mut w = 0usize;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw > budget {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

/// Replace the user's home directory prefix with `~`.
pub fn abbreviate_home(path: &str) -> String {
    if let Some(home) = dirs::home_dir() {
        let home_str = home.to_string_lossy();
        let home_trimmed = home_str.trim_end_matches(['/', '\\']);
        if !home_trimmed.is_empty() {
            if path == home_trimmed {
                return "~".to_string();
            }
            if let Some(rest) = path.strip_prefix(home_trimmed)
                && (rest.starts_with('/') || rest.starts_with('\\'))
            {
                return format!("~{rest}");
            }
        }
    }
    path.to_string()
}

/// Extract a clean project display name from a working directory path.
pub fn project_name_from_cwd(cwd: &str) -> String {
    let trimmed = cwd.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return cwd.to_string();
    }
    Path::new(trimmed)
        .file_name()
        .map(|s| sanitize_terminal_text(&s.to_string_lossy()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| sanitize_terminal_text(trimmed))
}

/// Redact common secret tokens in chat previews (API keys, GitHub tokens, Bearer strings).
pub fn redact_secrets(input: &str) -> String {
    let clean = sanitize_terminal_text(input);
    let mut out = Vec::new();
    for word in clean.split(' ') {
        let redacted = if word.starts_with("sk-ant-")
            || word.starts_with("sk-proj-")
            || (word.starts_with("sk-") && word.len() > 20)
            || word.starts_with("ghp_")
            || word.starts_with("gho_")
            || word.starts_with("ghu_")
            || word.starts_with("ghs_")
            || word.starts_with("github_pat_")
            || word.starts_with("AIzaSy")
        {
            "[REDACTED]"
        } else {
            word
        };
        out.push(redacted);
    }
    out.join(" ")
}

/// Parse ISO-8601 (`2026-12-13T00:00:00.123Z`), SQLite `datetime('now')` (`2026-12-13 00:00:00`),
/// or integer epoch seconds/milliseconds into Unix epoch milliseconds.
pub fn parse_timestamp_ms(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(num) = s.parse::<i64>() {
        if num <= 0 {
            return None;
        }
        return Some(if num > 10_000_000_000 {
            num as u64
        } else {
            (num as u64).saturating_mul(1000)
        });
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return u64::try_from(dt.timestamp_millis()).ok();
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
            let dt = DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc);
            return u64::try_from(dt.timestamp_millis()).ok();
        }
    }
    None
}

/// Normalize Windows backslashes to forward slashes for cross-platform path substring matching.
pub fn normalize_slashes(path: &str) -> String {
    path.replace('\\', "/")
}

/// Format byte sizes compactly for TUI display (e.g. `412M`, `1.4G`, `84K`).
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1}G", b / GIB)
    } else if b >= MIB {
        format!("{:.0}M", b / MIB)
    } else if b >= KIB {
        format!("{:.0}K", b / KIB)
    } else {
        format!("{bytes}B")
    }
}

/// Format token counts compactly (e.g. `1.2M`, `84.3k`, `920`).
pub fn format_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000_000 {
        format!("{:.2}B", tokens as f64 / 1_000_000_000.0)
    } else if tokens >= 1_000_000 {
        format!("{:.2}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

/// Format USD currency compactly (`$0.04`, `$1.82`, `$42.50`), normalizing `-0.0`.
pub fn format_usd(usd: f64) -> String {
    let clean = if !usd.is_finite() || usd.abs() < 1e-12 {
        0.0
    } else {
        usd
    };
    if clean < 0.0 {
        let abs = -clean;
        if abs < 0.01 {
            format!("-${abs:.4}")
        } else {
            format!("-${abs:.2}")
        }
    } else if clean < 0.01 && clean > 0.0 {
        format!("${clean:.4}")
    } else {
        format!("${clean:.2}")
    }
}

/// Format a duration in milliseconds into compact human-readable form (`4s`, `41m`, `2h15m`, `3d`).
pub fn format_duration_ms(duration_ms: u64) -> String {
    format_age(duration_ms, 0)
}

/// Format elapsed milliseconds into human-readable age (`12s`, `4m`, `2h15m`, `3d`).
pub fn format_age(now_ms: u64, since_ms: u64) -> String {
    let secs = now_ms.saturating_sub(since_ms) / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h{m:02}m")
        }
    } else {
        format!("{}d", secs / 86_400)
    }
}
