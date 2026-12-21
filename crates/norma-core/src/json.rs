use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;
use std::ops::Index;

pub use crate::json_parse::{JsonError, MAX_JSON_DEPTH, parse_json, parse_json_slice};

#[derive(Clone, Copy, Debug)]
pub enum JsonNumber {
    Int(i64),
    Uint(u64),
    Float(f64),
}

impl PartialEq for JsonNumber {
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Uint(a), Self::Uint(b)) => a == b,
            (Self::Int(a), Self::Uint(b)) => a >= 0 && a as u64 == b,
            (Self::Uint(a), Self::Int(b)) => b >= 0 && a == b as u64,
            (Self::Float(a), Self::Float(b)) => a == b,
            (Self::Float(a), Self::Int(b)) | (Self::Int(b), Self::Float(a)) => a == (b as f64),
            (Self::Float(a), Self::Uint(b)) | (Self::Uint(b), Self::Float(a)) => a == (b as f64),
        }
    }
}

impl JsonNumber {
    #[must_use]
    pub const fn as_i64(self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(v),
            Self::Uint(v) => {
                if v <= i64::MAX as u64 {
                    Some(v as i64)
                } else {
                    None
                }
            }
            Self::Float(_) => None,
        }
    }

    #[must_use]
    pub const fn as_u64(self) -> Option<u64> {
        match self {
            Self::Uint(v) => Some(v),
            Self::Int(v) => {
                if v >= 0 {
                    Some(v as u64)
                } else {
                    None
                }
            }
            Self::Float(_) => None,
        }
    }

    #[must_use]
    pub const fn as_f64(self) -> Option<f64> {
        match self {
            Self::Float(v) => {
                if v.is_finite() {
                    Some(v)
                } else {
                    None
                }
            }
            Self::Int(v) => Some(v as f64),
            Self::Uint(v) => Some(v as f64),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(JsonNumber),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

static NULL_JSON_VALUE: JsonValue = JsonValue::Null;

impl JsonValue {
    #[must_use]
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    #[must_use]
    pub const fn is_boolean(&self) -> bool {
        matches!(self, Self::Bool(_))
    }

    #[must_use]
    pub const fn is_number(&self) -> bool {
        matches!(self, Self::Number(_))
    }

    #[must_use]
    pub const fn is_string(&self) -> bool {
        matches!(self, Self::String(_))
    }

    #[must_use]
    pub const fn is_array(&self) -> bool {
        matches!(self, Self::Array(_))
    }

    #[must_use]
    pub const fn is_object(&self) -> bool {
        matches!(self, Self::Object(_))
    }

    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Number(n) => n.as_i64(),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Number(n) => n.as_u64(),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(n) => n.as_f64(),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_array(&self) -> Option<&Vec<Self>> {
        match self {
            Self::Array(arr) => Some(arr),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Self>> {
        match self {
            Self::Array(arr) => Some(arr),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_object(&self) -> Option<&BTreeMap<String, Self>> {
        match self {
            Self::Object(obj) => Some(obj),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_object_mut(&mut self) -> Option<&mut BTreeMap<String, Self>> {
        match self {
            Self::Object(obj) => Some(obj),
            _ => None,
        }
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Object(obj) => obj.get(key),
            _ => None,
        }
    }

    #[must_use]
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Self> {
        match self {
            Self::Object(obj) => obj.get_mut(key),
            _ => None,
        }
    }

    #[must_use]
    pub fn pointer(&self, pointer: &str) -> Option<&Self> {
        if pointer.is_empty() {
            return Some(self);
        }
        let rest = pointer.strip_prefix('/')?;
        let mut cur = self;
        for token in rest.split('/') {
            let unescaped = if token.contains('~') {
                decode_pointer_token(token)?
            } else {
                std::borrow::Cow::Borrowed(token)
            };
            cur = match cur {
                Self::Object(map) => map.get(unescaped.as_ref())?,
                Self::Array(arr) => {
                    let idx = parse_pointer_index(unescaped.as_ref())?;
                    arr.get(idx)?
                }
                _ => return None,
            };
        }
        Some(cur)
    }
}

fn decode_pointer_token(token: &str) -> Option<std::borrow::Cow<'_, str>> {
    let mut out = String::with_capacity(token.len());
    let bytes = token.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'~' {
            match bytes.get(i + 1) {
                Some(b'0') => {
                    out.push('~');
                    i += 2;
                    continue;
                }
                Some(b'1') => {
                    out.push('/');
                    i += 2;
                    continue;
                }
                _ => return None,
            }
        }
        let slice = token.get(i..)?;
        let ch = slice.chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    Some(std::borrow::Cow::Owned(out))
}

fn parse_pointer_index(tok: &str) -> Option<usize> {
    if tok == "0" {
        return Some(0);
    }
    let first = tok.as_bytes().first()?;
    if !matches!(first, b'1'..=b'9') || !tok.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    tok.parse::<usize>().ok()
}

impl Index<&str> for JsonValue {
    type Output = Self;

    fn index(&self, key: &str) -> &Self::Output {
        self.get(key).unwrap_or(&NULL_JSON_VALUE)
    }
}

impl Index<usize> for JsonValue {
    type Output = Self;

    fn index(&self, idx: usize) -> &Self::Output {
        self.as_array()
            .and_then(|arr| arr.get(idx))
            .unwrap_or(&NULL_JSON_VALUE)
    }
}

impl fmt::Display for JsonValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&to_json_string(self))
    }
}

impl From<bool> for JsonValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<i64> for JsonValue {
    fn from(v: i64) -> Self {
        Self::Number(JsonNumber::Int(v))
    }
}

impl From<i32> for JsonValue {
    fn from(v: i32) -> Self {
        Self::Number(JsonNumber::Int(i64::from(v)))
    }
}

impl From<u64> for JsonValue {
    fn from(v: u64) -> Self {
        Self::Number(JsonNumber::Uint(v))
    }
}

impl From<u32> for JsonValue {
    fn from(v: u32) -> Self {
        Self::Number(JsonNumber::Uint(u64::from(v)))
    }
}

impl From<usize> for JsonValue {
    fn from(v: usize) -> Self {
        Self::Number(JsonNumber::Uint(v as u64))
    }
}

impl From<f64> for JsonValue {
    fn from(v: f64) -> Self {
        if v.is_finite() {
            Self::Number(JsonNumber::Float(v))
        } else {
            Self::Null
        }
    }
}

impl From<&str> for JsonValue {
    fn from(v: &str) -> Self {
        Self::String(v.to_owned())
    }
}

impl From<String> for JsonValue {
    fn from(v: String) -> Self {
        Self::String(v)
    }
}

impl<T: Into<Self>> From<Option<T>> for JsonValue {
    fn from(v: Option<T>) -> Self {
        match v {
            Some(inner) => inner.into(),
            None => Self::Null,
        }
    }
}

impl<T: Into<Self>> From<Vec<T>> for JsonValue {
    fn from(v: Vec<T>) -> Self {
        Self::Array(v.into_iter().map(Into::into).collect())
    }
}

pub fn write_json_escaped_str(out: &mut String, s: &str) {
    out.push('"');
    let mut last_copied = 0usize;
    for (idx, b) in s.bytes().enumerate() {
        let esc = match b {
            b'"' => Some("\\\""),
            b'\\' => Some("\\\\"),
            0x08 => Some("\\b"),
            0x0C => Some("\\f"),
            b'\n' => Some("\\n"),
            b'\r' => Some("\\r"),
            b'\t' => Some("\\t"),
            0x00..=0x1F => None,
            _ => continue,
        };
        if idx > last_copied
            && let Some(chunk) = s.get(last_copied..idx)
        {
            out.push_str(chunk);
        }
        if let Some(code) = esc {
            out.push_str(code);
        } else {
            let _ = write!(out, "\\u{b:04x}");
        }
        last_copied = idx + 1;
    }
    if last_copied < s.len()
        && let Some(tail) = s.get(last_copied..)
    {
        out.push_str(tail);
    }
    out.push('"');
}

pub fn write_json_number(out: &mut String, n: JsonNumber) {
    match n {
        JsonNumber::Int(v) => {
            let _ = write!(out, "{v}");
        }
        JsonNumber::Uint(v) => {
            let _ = write!(out, "{v}");
        }
        JsonNumber::Float(v) => {
            if v.is_finite() {
                let _ = write!(out, "{v}");
            } else {
                out.push_str("null");
            }
        }
    }
}

pub fn write_json_value(out: &mut String, val: &JsonValue) {
    match val {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        JsonValue::Number(n) => write_json_number(out, *n),
        JsonValue::String(s) => write_json_escaped_str(out, s),
        JsonValue::Array(arr) => {
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json_value(out, item);
            }
            out.push(']');
        }
        JsonValue::Object(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json_escaped_str(out, k);
                out.push(':');
                write_json_value(out, v);
            }
            out.push('}');
        }
    }
}

#[must_use]
pub fn to_json_string(val: &JsonValue) -> String {
    let mut out = String::new();
    write_json_value(&mut out, val);
    out
}

fn write_json_pretty_inner(out: &mut String, val: &JsonValue, indent: usize) {
    match val {
        JsonValue::Array(arr) => {
            if arr.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                for _ in 0..(indent + 2) {
                    out.push(' ');
                }
                write_json_pretty_inner(out, item, indent + 2);
            }
            out.push('\n');
            for _ in 0..indent {
                out.push(' ');
            }
            out.push(']');
        }
        JsonValue::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                for _ in 0..(indent + 2) {
                    out.push(' ');
                }
                write_json_escaped_str(out, k);
                out.push_str(": ");
                write_json_pretty_inner(out, v, indent + 2);
            }
            out.push('\n');
            for _ in 0..indent {
                out.push(' ');
            }
            out.push('}');
        }
        _ => write_json_value(out, val),
    }
}

#[must_use]
pub fn to_json_pretty(val: &JsonValue) -> String {
    let mut out = String::new();
    write_json_pretty_inner(&mut out, val, 0);
    out
}

pub trait ToJson {
    fn to_json(&self) -> JsonValue;
    fn write_json(&self, out: &mut String) {
        write_json_value(out, &self.to_json());
    }
}

pub trait FromJson: Sized {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError>;
}

#[must_use]
pub fn to_json_vec<T: ToJson>(val: &T) -> Vec<u8> {
    let mut out = String::new();
    val.write_json(&mut out);
    out.into_bytes()
}

pub fn from_json_str<T: FromJson>(s: &str) -> Result<T, JsonError> {
    let v = parse_json(s)?;
    T::from_json(&v)
}

#[macro_export]
macro_rules! json_val {
    (null) => {
        $crate::json::JsonValue::Null
    };
    (true) => {
        $crate::json::JsonValue::Bool(true)
    };
    (false) => {
        $crate::json::JsonValue::Bool(false)
    };
    ([]) => {
        $crate::json::JsonValue::Array(::std::vec::Vec::new())
    };
    ([ $($elem:tt),+ $(,)? ]) => {
        $crate::json::JsonValue::Array(::std::vec![ $( $crate::json_val!($elem) ),+ ])
    };
    ({ $($tt:tt)* }) => {
        $crate::json_obj!({ $($tt)* })
    };
    ($other:expr) => {
        $crate::json::JsonValue::from($other)
    };
}

#[macro_export]
macro_rules! json_obj {
    ({}) => {
        $crate::json::JsonValue::Object(::std::collections::BTreeMap::new())
    };
    ({ $($key:tt : $val:tt),+ $(,)? }) => {{
        let mut map = ::std::collections::BTreeMap::new();
        $(
            map.insert(::std::string::String::from($key), $crate::json_val!($val));
        )+
        $crate::json::JsonValue::Object(map)
    }};
    ($($key:tt : $val:tt),* $(,)?) => {{
        let mut map = ::std::collections::BTreeMap::new();
        $(
            map.insert(::std::string::String::from($key), $crate::json_val!($val));
        )*
        $crate::json::JsonValue::Object(map)
    }};
}

pub use crate::{json_obj, json_val};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_parse_escape_surrogate_and_pointer_roundtrip() {
        let raw = r#"{"a":[1,-2,3.5,true,null,"\u4E2D\uD83D\uDE80"],"~k/v":"ok"}"#;
        let v = parse_json(raw).expect("valid json");
        assert_eq!(v["a"][0].as_i64(), Some(1));
        assert_eq!(v["a"][1].as_i64(), Some(-2));
        assert_eq!(v["a"][2].as_f64(), Some(3.5));
        assert_eq!(v["a"][3].as_bool(), Some(true));
        assert!(v["a"][4].is_null());
        assert_eq!(v["a"][5].as_str(), Some("中🚀"));
        assert_eq!(v.pointer("/a/5").and_then(JsonValue::as_str), Some("中🚀"));
        assert_eq!(v.pointer("/~0k~1v").and_then(JsonValue::as_str), Some("ok"));
        assert!(v["missing"].is_null());

        let reparsed = parse_json(&to_json_string(&v)).expect("roundtrip");
        assert_eq!(reparsed, v);
        let pretty = to_json_pretty(&v);
        assert_eq!(parse_json(&pretty).expect("pretty roundtrip"), v);
    }

    #[test]
    fn json_rejects_depth_trailing_tokens_and_bad_surrogates() {
        let too_deep = format!(
            "{}{}",
            "[".repeat(MAX_JSON_DEPTH + 1),
            "]".repeat(MAX_JSON_DEPTH + 1)
        );
        assert!(parse_json(&too_deep).is_err());

        let at_limit = format!(
            "{}{}",
            "[".repeat(MAX_JSON_DEPTH),
            "]".repeat(MAX_JSON_DEPTH)
        );
        assert!(parse_json(&at_limit).is_ok());

        assert!(parse_json("123 456").is_err());
        assert!(parse_json("01").is_err());
        assert!(parse_json(r#""\uD83D""#).is_err());
        assert!(parse_json(r#""\uDE80""#).is_err());
        assert!(parse_json("\"line\nbreak\"").is_err());
    }

    #[test]
    fn json_macros_build_nested_values() {
        let obj = json_obj!({
            "name": "norma",
            "count": 42u32,
            "active": true,
            "tags": ["a", "b"],
            "nested": { "empty": null },
        });
        assert_eq!(obj["name"].as_str(), Some("norma"));
        assert_eq!(obj["count"].as_u64(), Some(42));
        assert_eq!(obj["tags"][1].as_str(), Some("b"));
        assert!(obj["nested"]["empty"].is_null());
    }
}
