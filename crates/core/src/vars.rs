//! `{{variable}}` substitution.
//! Supports `{{ name }}` (whitespace trimmed) and dynamic vars `{{$timestamp}}`, `{{$isoTimestamp}}`,
//! `{{$uuid}}`, `{{$randomInt}}`. Unknown variables are left as-is.
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum nesting depth when variable values reference other variables.
const MAX_DEPTH: usize = 5;
/// Maximum bytes of expansion overhead added beyond the input length (prevents OOM on
/// exponential self-referential variables like `a = "{{a}}{{a}}..."`).
const MAX_EXPANSION_BYTES: usize = 1024 * 1024;

/// Replace all `{{name}}` occurrences using `vars` (later entries win on duplicate names).
/// Variable values may themselves reference other variables (resolve up to 5 levels deep).
pub fn substitute(input: &str, vars: &[(String, String)]) -> String {
    substitute_impl(input, vars, true)
}

/// Names of variables referenced in `input` that are not defined in `vars` (ignores `$` dynamic vars).
pub fn undefined_variables(input: &str, vars: &[(String, String)]) -> Vec<String> {
    let resolved = substitute_impl(input, vars, false);
    let map = var_map(vars);
    let mut out: Vec<String> = Vec::new();
    scan(&resolved, |name| {
        if !name.starts_with('$') && !map.contains_key(name) && !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
        None
    });
    out
}

/// Names of all variables referenced in `input` (without resolving them), in order of first use.
pub fn referenced_variables(input: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    scan(input, |name| {
        if !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
        None
    });
    out
}

fn var_map(vars: &[(String, String)]) -> HashMap<&str, &str> {
    vars.iter().map(|(k, v)| (k.trim(), v.as_str())).collect()
}

fn substitute_impl(input: &str, vars: &[(String, String)], dynamic: bool) -> String {
    if !input.contains("{{") {
        return input.to_string();
    }
    let map = var_map(vars);
    let max_len = input.len().saturating_add(MAX_EXPANSION_BYTES);
    let mut current = input.to_string();
    for _ in 0..=MAX_DEPTH {
        let mut changed = false;
        let (next, capped) = scan_capped(&current, max_len, |name| {
            let value = match map.get(name) {
                Some(v) => Some((*v).to_string()),
                None if dynamic => dynamic_value(name),
                None => None,
            };
            if value.is_some() {
                changed = true;
            }
            value
        });
        current = next;
        if capped || !changed || !current.contains("{{") {
            break;
        }
    }
    current
}

/// Walks `input`, calling `f` for every `{{name}}` with the trimmed name. If `f` returns a value
/// the placeholder is replaced, otherwise it is kept verbatim.
fn scan(input: &str, f: impl FnMut(&str) -> Option<String>) -> String {
    scan_capped(input, usize::MAX, f).0
}

fn scan_capped(
    input: &str,
    max_len: usize,
    mut f: impl FnMut(&str) -> Option<String>,
) -> (String, bool) {
    let mut out = String::with_capacity(input.len().min(max_len));
    let mut rest = input;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return (out, false);
        };
        let inner = &after[..end];
        // `{{ a {{b}}`: restart at the innermost opening braces.
        if let Some(k) = inner.rfind("{{") {
            out.push_str(&rest[start..start + 2 + k]);
            rest = &rest[start + 2 + k..];
            continue;
        }
        let name = inner.trim();
        let valid = !name.is_empty() && !name.contains(['{', '}', '\n', '\r']);
        match valid.then(|| f(name)).flatten() {
            Some(value) => {
                let tail_len = after.len() - (end + 2);
                if out
                    .len()
                    .saturating_add(value.len())
                    .saturating_add(tail_len)
                    > max_len
                {
                    out.push_str(&rest[start..]);
                    return (out, true);
                }
                out.push_str(&value);
            }
            None => out.push_str(&rest[start..start + 2 + end + 2]),
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    (out, false)
}

fn dynamic_value(name: &str) -> Option<String> {
    match name {
        "$timestamp" => Some(unix_now().0.to_string()),
        "$isoTimestamp" => {
            let (secs, millis) = unix_now();
            Some(iso_timestamp(secs, millis))
        }
        "$uuid" | "$guid" | "$randomUUID" => Some(uuid_v4()),
        "$randomInt" => Some((random_u64() % 1000).to_string()),
        _ => None,
    }
}

fn unix_now() -> (i64, u32) {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (d.as_secs() as i64, d.subsec_millis())
}

/// Formats a unix timestamp as RFC 3339 UTC with milliseconds, e.g. `2024-01-31T12:00:00.000Z`.
pub fn iso_timestamp(secs: i64, millis: u32) -> String {
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

/// Howard Hinnant's days-from-civil inverse.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Random bits from std's randomly seeded SipHash (seeded from the OS per `RandomState`).
fn random_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    h.write_u128(nanos);
    h.finish()
}

/// Random (version 4) UUID string.
pub fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&random_u64().to_le_bytes());
    b[8..].copy_from_slice(&random_u64().to_le_bytes());
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn simple_and_trimmed() {
        let vars = v(&[("host", "example.com"), ("id", "42")]);
        assert_eq!(
            substitute("https://{{host}}/x/{{ id }}", &vars),
            "https://example.com/x/42"
        );
    }

    #[test]
    fn later_entries_win() {
        let vars = v(&[("a", "1"), ("a", "2")]);
        assert_eq!(substitute("{{a}}", &vars), "2");
    }

    #[test]
    fn nested() {
        let vars = v(&[
            ("base", "{{scheme}}://{{host}}"),
            ("scheme", "https"),
            ("host", "{{sub}}.x.io"),
            ("sub", "api"),
        ]);
        assert_eq!(substitute("{{base}}/v1", &vars), "https://api.x.io/v1");
    }

    #[test]
    fn self_reference_terminates() {
        let vars = v(&[("a", "x{{a}}")]);
        let out = substitute("{{a}}", &vars);
        assert!(out.starts_with("xxxxx"));
    }

    #[test]
    fn exponential_expansion_is_capped() {
        let bomb = "{{a}}".repeat(20);
        let vars = v(&[("a", &bomb)]);
        let out = substitute("{{a}}", &vars);
        assert!(out.len() <= "{{a}}".len() + MAX_EXPANSION_BYTES);
    }

    #[test]
    fn unknown_left_untouched() {
        let vars = v(&[("a", "1")]);
        assert_eq!(
            substitute("{{a}} {{ b }} {{}} {{ {{a}} }} {{unterminated", &vars),
            "1 {{ b }} {{}} {{ 1 }} {{unterminated"
        );
        assert_eq!(substitute(r#"{"a":{"b":1}}"#, &vars), r#"{"a":{"b":1}}"#);
    }

    #[test]
    fn dynamic() {
        let ts: i64 = substitute("{{$timestamp}}", &[]).parse().unwrap();
        assert!(ts > 1_700_000_000);
        let iso = substitute("{{$isoTimestamp}}", &[]);
        assert_eq!(iso.len(), 24);
        assert!(iso.ends_with('Z') && iso.as_bytes()[10] == b'T');
        let u = substitute("{{ $uuid }}", &[]);
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert_ne!(u, substitute("{{$uuid}}", &[]));
        let n: u32 = substitute("{{$randomInt}}", &[]).parse().unwrap();
        assert!(n < 1000);
        assert_eq!(substitute("{{$nope}}", &[]), "{{$nope}}");
    }

    #[test]
    fn iso_format() {
        assert_eq!(iso_timestamp(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_timestamp(1_709_210_096, 7), "2024-02-29T12:34:56.007Z");
        assert_eq!(iso_timestamp(951_782_400, 0), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn undefined() {
        let vars = v(&[("a", "{{c}}"), ("b", "1")]);
        assert_eq!(
            undefined_variables("{{a}} {{b}} {{d}} {{d}} {{$uuid}}", &vars),
            vec!["c", "d"]
        );
        assert_eq!(referenced_variables("{{a}} {{ b }} {{a}}"), vec!["a", "b"]);
    }
}
