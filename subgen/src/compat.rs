use serde_json::Value;
use std::{fmt::Write, sync::LazyLock};

pub(crate) fn round2(n: f64) -> String {
    let mut s = format!("{n:.2}");
    if s.ends_with('0') {
        s.pop();
    }
    s
}
pub(crate) fn quote(s: &str, safe: &[u8], plus: bool) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) || safe.contains(&b) {
            out.push(b as char);
        } else if b == b' ' && plus {
            out.push('+');
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}
fn json_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            _ => {
                for w in c.encode_utf16(&mut [0; 2]) {
                    let _ = write!(out, "\\u{w:04x}");
                }
            }
        }
    }
    out.push('"');
}
pub(crate) fn py_json(v: &Value, indent: Option<usize>, sort: bool) -> String {
    fn sep(o: &mut String, i: Option<usize>, level: usize) {
        if let Some(i) = i {
            o.push('\n');
            o.extend(std::iter::repeat_n(' ', i * level));
        }
    }
    fn emit(o: &mut String, v: &Value, i: Option<usize>, d: usize, sort: bool) {
        match v {
            Value::String(s) => json_string(o, s),
            Value::Array(a) => {
                o.push('[');
                for (j, v) in a.iter().enumerate() {
                    if j > 0 {
                        o.push(',');
                        if i.is_none() {
                            o.push(' ');
                        }
                    }
                    sep(o, i, d + 1);
                    emit(o, v, i, d + 1, sort);
                }
                if !a.is_empty() {
                    sep(o, i, d);
                }
                o.push(']');
            }
            Value::Object(m) => {
                o.push('{');
                let mut entries: Vec<_> = m.iter().collect();
                if sort {
                    entries.sort_by_key(|(k, _)| *k);
                }
                for (j, (k, v)) in entries.iter().enumerate() {
                    if j > 0 {
                        o.push(',');
                        if i.is_none() {
                            o.push(' ');
                        }
                    }
                    sep(o, i, d + 1);
                    json_string(o, k);
                    o.push_str(": ");
                    emit(o, v, i, d + 1, sort);
                }
                if !m.is_empty() {
                    sep(o, i, d);
                }
                o.push('}');
            }
            Value::Number(n) => {
                let raw = n.to_string();
                if let Some((m, e)) = raw.split_once('e') {
                    let e = e.parse::<i16>().unwrap_or(0);
                    let _ = write!(
                        o,
                        "{m}e{}{:02}",
                        if e < 0 { '-' } else { '+' },
                        e.unsigned_abs()
                    );
                } else {
                    o.push_str(&raw);
                }
            }
            _ => o.push_str(&v.to_string()),
        }
    }
    let mut out = String::new();
    emit(&mut out, v, indent, 0, sort);
    out
}
pub(crate) fn py_list(list: &[String]) -> String {
    let mut out = String::from("[");
    for (n, s) in list.iter().enumerate() {
        if n != 0 {
            out.push_str(", ");
        }
        let delim = if s.contains('\'') && !s.contains('"') {
            '"'
        } else {
            '\''
        };
        out.push(delim);
        for c in s.chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if c == delim => {
                    out.push('\\');
                    out.push(c);
                }
                c if c.is_control() || (c.is_whitespace() && c != ' ') => {
                    let n = c as u32;
                    if n <= 0xff {
                        let _ = write!(out, "\\x{n:02x}");
                    } else {
                        let _ = write!(out, "\\u{n:04x}");
                    }
                }
                _ => out.push(c),
            }
        }
        out.push(delim);
    }
    out.push(']');
    out
}

static YAML_TYPED: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(concat!(
        r"^(?:(?i:yes|no|true|false|on|off|null|\.nan|\.inf)|~|<<|=|",
        r"[-+]?(?:0b[01_]+|0x[0-9a-fA-F_]+|0[0-7_]+|0|[1-9][0-9_]*|[1-9][0-9_]*(?::[0-5]?[0-9])+|",
        r"[0-9][0-9_]*\.[0-9_]*(?:[eE][-+][0-9]+)?|\.[0-9_]+(?:[eE][-+][0-9]+)?|(?i:\.inf))|",
        r"[0-9]{4}-[0-9]{2}-[0-9]{2}(?:[Tt ].*)?)$"
    ))
    .expect("valid YAML resolver regex")
});
fn scalar(v: &Value, column: usize, indent: usize, key: bool) -> String {
    let Some(s) = v.as_str() else {
        return v.to_string();
    };
    if s.is_empty() {
        return "''".into();
    }
    if s.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}'
            )
    }) {
        let mut o = String::from("\"");
        for c in s.chars() {
            let escaped = match c {
                '\0' => "0",
                '\x07' => "a",
                '\x08' => "b",
                '\t' => "t",
                '\n' => "n",
                '\x0b' => "v",
                '\x0c' => "f",
                '\r' => "r",
                '\x1b' => "e",
                '"' => "\"",
                '\\' => "\\",
                '\u{85}' => "N",
                '\u{a0}' => "_",
                '\u{2028}' => "L",
                '\u{2029}' => "P",
                _ => "",
            };
            if !escaped.is_empty() {
                o.push('\\');
                o.push_str(escaped);
            } else if c.is_control()
                || matches!(c, '\u{feff}' | '\u{fffe}' | '\u{ffff}')
                || c as u32 > 0xffff
            {
                let n = c as u32;
                if n <= 0xff {
                    let _ = write!(o, "\\x{n:02X}");
                } else if n <= 0xffff {
                    let _ = write!(o, "\\u{n:04X}");
                } else {
                    let _ = write!(o, "\\U{n:08X}");
                }
            } else {
                o.push(c);
            }
        }
        o.push('"');
        return o;
    }
    let ws = |c: char| {
        matches!(
            c,
            ' ' | '\t' | '\n' | '\r' | '\0' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    };
    let mut chars = s.chars();
    let first = chars.next().unwrap_or_default();
    let end_or_ws = |c: Option<char>| c.is_none_or(ws);
    let quoted = YAML_TYPED.is_match(s)
        || s.starts_with("---")
        || s.starts_with("...")
        || s.starts_with(' ')
        || s.ends_with(' ')
        || "#,[]{}&*!|>'\"%@`".contains(first)
        || (matches!(first, '?' | ':' | '-') && end_or_ws(chars.next()))
        || s.match_indices(':')
            .any(|(i, _)| end_or_ws(s[i + 1..].chars().next()))
        || s.match_indices('#')
            .any(|(i, _)| s[..i].chars().next_back().is_some_and(ws));
    let mut o = String::new();
    let mut col = column;
    if quoted {
        o.push('\'');
        col += 1;
    }
    let mut p = None;
    for (i, c) in s.char_indices() {
        if c == ' '
            && !key
            && col > 80
            && Some(' ') != p
            && i > 0
            && s.as_bytes().get(i + 1).is_some_and(|&b| b != b' ')
        {
            o.push('\n');
            o.extend(std::iter::repeat_n(' ', indent));
            col = indent;
        } else if c == '\'' && quoted {
            o.push_str("''");
            col += 2;
        } else {
            o.push(c);
            col += 1;
        }
        p = Some(c);
    }
    if quoted {
        o.push('\'');
    }
    o
}
pub(crate) fn yaml(v: &Value, sort: bool) -> String {
    fn not_empty(v: &Value) -> bool {
        v.as_array().is_some_and(|a| !a.is_empty()) || v.as_object().is_some_and(|o| !o.is_empty())
    }
    fn emit(out: &mut String, v: &Value, id: usize, skip_indent: bool, sort: bool) {
        let pad = |out: &mut String, n: usize| out.extend(std::iter::repeat_n(' ', n));
        match v {
            Value::Object(m) if !m.is_empty() => {
                let mut entries: Vec<_> = m.iter().collect();
                if sort {
                    entries.sort_by_key(|(k, _)| *k);
                }
                for (n, (k, v)) in entries.into_iter().enumerate() {
                    if !skip_indent || n > 0 {
                        pad(out, id);
                    }
                    let k = scalar(&Value::String(k.clone()), id, id, true);
                    out.push_str(&k);
                    out.push(':');
                    if not_empty(v) {
                        out.push('\n');
                        emit(out, v, if v.is_array() { id } else { id + 2 }, false, sort);
                    } else {
                        out.push(' ');
                        out.push_str(&scalar(v, id + k.chars().count() + 2, id + 2, false));
                        out.push('\n');
                    }
                }
            }
            Value::Array(a) if !a.is_empty() => {
                for (n, v) in a.iter().enumerate() {
                    if !skip_indent || n > 0 {
                        pad(out, id);
                    }
                    out.push_str("- ");
                    if not_empty(v) {
                        emit(out, v, id + 2, true, sort);
                    } else {
                        out.push_str(&scalar(v, id + 2, id + 2, false));
                        out.push('\n');
                    }
                }
            }
            _ => {
                pad(out, id);
                out.push_str(&scalar(v, id, id, false));
                out.push('\n');
            }
        }
    }
    let mut out = String::new();
    emit(&mut out, v, 0, false, sort);
    out
}
