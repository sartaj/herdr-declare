//! Ordered YAML tree with PyYAML 1.1 typing, plus Python-flavoured repr/str helpers.
use indexmap::IndexMap;
use serde_json::Value;
use std::hash::{Hash, Hasher};

use crate::pyfmt::{py_float_repr, py_str_repr};

/// 1-based line and column of a node's first character.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mark {
    pub line: usize,
    pub col: usize,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub kind: NodeKind,
    pub mark: Mark,
}

#[derive(Clone, Debug)]
pub enum NodeKind {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Date(String),
    DateTime(String),
    Seq(Vec<Node>),
    Map(IndexMap<Key, Node>),
}

/// A mapping key: a scalar node compared by value with Python's equality (`1 == True == 1.0`).
#[derive(Clone, Debug)]
pub struct Key(pub Node);

impl Key {
    pub fn s(x: &str) -> Key {
        Key(Node::new(NodeKind::Str(x.to_string())))
    }
    fn canon(&self) -> String {
        match &self.0.kind {
            NodeKind::Null => "n".into(),
            NodeKind::Bool(b) => format!("#{}", *b as i64),
            NodeKind::Int(i) => format!("#{i}"),
            NodeKind::Float(f) => {
                if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e15 {
                    format!("#{}", *f as i64)
                } else {
                    format!("f{}", f.to_bits())
                }
            }
            NodeKind::Str(s) => format!("s{s}"),
            NodeKind::Date(s) => format!("d{s}"),
            NodeKind::DateTime(s) => format!("t{s}"),
            NodeKind::Seq(_) | NodeKind::Map(_) => "x".into(),
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        self.0.as_str()
    }
    /// Python `str(key)`.
    pub fn py_str(&self) -> String {
        self.0.py_str()
    }
    /// The key as a JSON object key (what `json.dumps` would write).
    pub fn json_key(&self) -> String {
        key_string(self)
    }
    /// Python `repr(key)`.
    pub fn repr(&self) -> String {
        self.0.repr()
    }
}

impl PartialEq for Key {
    fn eq(&self, o: &Key) -> bool {
        self.canon() == o.canon()
    }
}
impl Eq for Key {}
impl Hash for Key {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.canon().hash(h)
    }
}

impl Node {
    pub fn new(kind: NodeKind) -> Node {
        Node { kind, mark: Mark::default() }
    }
    pub fn string(s: &str) -> Node {
        Node::new(NodeKind::Str(s.to_string()))
    }
    pub fn get(&self, k: &str) -> Option<&Node> {
        match &self.kind {
            NodeKind::Map(m) => m.get(&Key::s(k)),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match &self.kind {
            NodeKind::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_map(&self) -> Option<&IndexMap<Key, Node>> {
        match &self.kind {
            NodeKind::Map(m) => Some(m),
            _ => None,
        }
    }
    pub fn as_seq(&self) -> Option<&Vec<Node>> {
        match &self.kind {
            NodeKind::Seq(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match &self.kind {
            NodeKind::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match &self.kind {
            NodeKind::Int(i) => Some(*i),
            _ => None,
        }
    }
    pub fn is_null(&self) -> bool {
        matches!(self.kind, NodeKind::Null)
    }
    pub fn is_map(&self) -> bool {
        matches!(self.kind, NodeKind::Map(_))
    }
    /// Python truthiness.
    pub fn truthy(&self) -> bool {
        match &self.kind {
            NodeKind::Null => false,
            NodeKind::Bool(b) => *b,
            NodeKind::Int(i) => *i != 0,
            NodeKind::Float(f) => *f != 0.0,
            NodeKind::Str(s) => !s.is_empty(),
            NodeKind::Date(_) | NodeKind::DateTime(_) => true,
            NodeKind::Seq(s) => !s.is_empty(),
            NodeKind::Map(m) => !m.is_empty(),
        }
    }
    /// Python `repr()`.
    pub fn repr(&self) -> String {
        match &self.kind {
            NodeKind::Null => "None".into(),
            NodeKind::Bool(true) => "True".into(),
            NodeKind::Bool(false) => "False".into(),
            NodeKind::Int(i) => i.to_string(),
            NodeKind::Float(f) => py_float_repr(*f),
            NodeKind::Str(s) => py_str_repr(s),
            NodeKind::Date(s) => format!("datetime.date({})", date_args(s)),
            NodeKind::DateTime(s) => format!("datetime.datetime({})", date_args(s)),
            NodeKind::Seq(v) => format!("[{}]", v.iter().map(Node::repr).collect::<Vec<_>>().join(", ")),
            NodeKind::Map(m) => format!(
                "{{{}}}",
                m.iter().map(|(k, v)| format!("{}: {}", k.repr(), v.repr())).collect::<Vec<_>>().join(", ")
            ),
        }
    }
    /// Python `str()`.
    pub fn py_str(&self) -> String {
        match &self.kind {
            NodeKind::Str(s) => s.clone(),
            NodeKind::Date(s) | NodeKind::DateTime(s) => s.clone(),
            _ => self.repr(),
        }
    }
    /// The internal dict form: dates become their text, non-string keys their `str()`.
    pub fn to_value(&self) -> Value {
        match &self.kind {
            NodeKind::Null => Value::Null,
            NodeKind::Bool(b) => Value::Bool(*b),
            NodeKind::Int(i) => Value::from(*i),
            NodeKind::Float(f) => serde_json::Number::from_f64(*f).map(Value::Number).unwrap_or(Value::Null),
            NodeKind::Str(s) | NodeKind::Date(s) | NodeKind::DateTime(s) => Value::String(s.clone()),
            NodeKind::Seq(v) => Value::Array(v.iter().map(Node::to_value).collect()),
            NodeKind::Map(m) => {
                Value::Object(m.iter().map(|(k, v)| (key_string(k), v.to_value())).collect())
            }
        }
    }
}

fn key_string(k: &Key) -> String {
    match &k.0.kind {
        NodeKind::Bool(b) => if *b { "true" } else { "false" }.into(),
        NodeKind::Null => "null".into(),
        _ => k.py_str(),
    }
}

/// "2026-01-02 03:04:05" -> "2026, 1, 2, 3, 4, 5"
fn date_args(s: &str) -> String {
    let parts: Vec<String> = s
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .take(6)
        .map(|p| p.trim_start_matches('0').to_string())
        .map(|p| if p.is_empty() { "0".into() } else { p })
        .collect();
    let mut parts = parts;
    if parts.len() == 6 && parts[5] == "0" {
        parts.pop();
    }
    parts.join(", ")
}

/// Python `type(v).__name__` for a manifest node.
pub fn py_type_name(v: &Node) -> &'static str {
    match &v.kind {
        NodeKind::Null => "NoneType",
        NodeKind::Bool(_) => "bool",
        NodeKind::Int(_) => "int",
        NodeKind::Float(_) => "float",
        NodeKind::Str(_) => "str",
        NodeKind::Date(_) => "date",
        NodeKind::DateTime(_) => "datetime",
        NodeKind::Seq(_) => "list",
        NodeKind::Map(_) => "dict",
    }
}
