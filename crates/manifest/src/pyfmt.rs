//! Python-compatible text helpers: repr, string.Formatter field parsing, regex validity.
use serde_json::Value;

fn printable(c: char) -> bool {
    let u = c as u32;
    if u < 0x20 || u == 0x7f || (0x80..=0xa0).contains(&u) || u == 0xad {
        return false;
    }
    !matches!(u, 0x2000..=0x200f | 0x2028..=0x202f | 0x205f..=0x206f | 0x3000 | 0xfeff | 0xe000..=0xf8ff)
}

/// Python `repr()` of a str.
pub fn py_str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut o = String::with_capacity(s.len() + 2);
    o.push(quote);
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if c == quote => {
                o.push('\\');
                o.push(c)
            }
            c if !printable(c) => {
                let u = c as u32;
                if u <= 0xff {
                    o.push_str(&format!("\\x{u:02x}"))
                } else if u <= 0xffff {
                    o.push_str(&format!("\\u{u:04x}"))
                } else {
                    o.push_str(&format!("\\U{u:08x}"))
                }
            }
            c => o.push(c),
        }
    }
    o.push(quote);
    o
}

/// Python `repr()` of a float.
pub fn py_float_repr(f: f64) -> String {
    if f.is_nan() {
        return "nan".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf" } else { "-inf" }.into();
    }
    if f == 0.0 {
        return if f.is_sign_negative() { "-0.0" } else { "0.0" }.into();
    }
    let e = format!("{f:e}"); // e.g. -1.5e-7
    let (mant, exp) = e.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let neg = mant.starts_with('-');
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let sign = if neg { "-" } else { "" };
    if (-4..16).contains(&exp) {
        if exp >= 0 {
            let int_len = exp as usize + 1;
            let mut d = digits.clone();
            while d.len() < int_len {
                d.push('0');
            }
            let (i, fr) = d.split_at(int_len);
            format!("{sign}{i}.{}", if fr.is_empty() { "0" } else { fr })
        } else {
            format!("{sign}0.{}{digits}", "0".repeat((-exp - 1) as usize))
        }
    } else {
        let (h, t) = digits.split_at(1);
        let m = if t.is_empty() { h.to_string() } else { format!("{h}.{t}") };
        format!("{sign}{m}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
    }
}

/// Python `repr()` of a JSON-shaped value.
pub fn py_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                py_float_repr(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(s) => py_str_repr(s),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter().map(|(k, v)| format!("{}: {}", py_str_repr(k), py_repr(v))).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// Python `repr()` of a list of strings.
pub fn repr_list<S: AsRef<str>>(items: &[S]) -> String {
    format!("[{}]", items.iter().map(|s| py_str_repr(s.as_ref())).collect::<Vec<_>>().join(", "))
}

/// Python `type(v).__name__` of a JSON-shaped value.
pub fn value_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                "int"
            } else {
                "float"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Python truthiness of a JSON-shaped value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// The field names (`Some` entries) of `string.Formatter().parse(s)`, or its ValueError text.
/// A port of CPython's MarkupIterator_next / parse_field.
pub fn formatter_fields(s: &str) -> Result<Vec<String>, String> {
    let c: Vec<char> = s.chars().collect();
    let end = c.len();
    let mut pos = 0usize;
    let mut out = Vec::new();
    while pos < end {
        let mut markup = false;
        let mut ch = ' ';
        while pos < end {
            ch = c[pos];
            pos += 1;
            if ch == '{' || ch == '}' {
                markup = true;
                break;
            }
        }
        let at_end = pos >= end;
        if markup && ch == '}' && (at_end || c[pos] != '}') {
            return Err("Single '}' encountered in format string".into());
        }
        if markup && at_end && ch == '{' {
            return Err("Single '{' encountered in format string".into());
        }
        if !at_end && markup {
            if c[pos] == ch {
                pos += 1;
                markup = false;
            }
        }
        if !markup {
            continue;
        }
        // parse_field
        let name_start = pos;
        let mut ch = ' ';
        while pos < end {
            ch = c[pos];
            pos += 1;
            match ch {
                '{' => return Err("unexpected '{' in field name".into()),
                '[' => {
                    while pos < end && c[pos] != ']' {
                        pos += 1;
                    }
                    continue;
                }
                '}' | ':' | '!' => break,
                _ => continue,
            }
        }
        let name_end = pos.saturating_sub(1).max(name_start);
        let name: String = c[name_start..name_end].iter().collect();
        if ch == '!' || ch == ':' {
            if ch == '!' {
                if pos >= end {
                    return Err("end of string while looking for conversion specifier".into());
                }
                pos += 1; // the conversion character
                if pos < end {
                    let c2 = c[pos];
                    pos += 1;
                    if c2 == '}' {
                        out.push(name);
                        continue;
                    }
                    if c2 != ':' {
                        return Err("expected ':' after conversion specifier".into());
                    }
                }
            }
            let mut count = 1;
            let mut done = false;
            while pos < end {
                let c3 = c[pos];
                pos += 1;
                if c3 == '{' {
                    count += 1;
                } else if c3 == '}' {
                    count -= 1;
                    if count == 0 {
                        done = true;
                        break;
                    }
                }
            }
            if !done {
                return Err("unmatched '{' in format spec".into());
            }
        } else if ch != '}' {
            return Err("expected '}' before end of string".into());
        }
        out.push(name);
    }
    Ok(out)
}

/// Does the pattern compile (Python `re.compile` validity, approximated with fancy-regex)?
pub fn regex_ok(s: &str) -> bool {
    fancy_regex::Regex::new(s).is_ok()
}
