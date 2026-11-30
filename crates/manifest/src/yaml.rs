//! YAML loading that behaves like PyYAML `safe_load` with duplicate keys rejected.
//! yaml-rust2 supplies parser events only; the tree and the YAML 1.1 scalar typing are ours.
use indexmap::IndexMap;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;
use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser, Tag};
use yaml_rust2::scanner::{Marker, TScalarStyle};

use crate::node::{Key, Mark, Node, NodeKind};
use crate::ConfigError;

#[derive(Clone)]
enum P {
    Scalar(Node),
    /// A plain `<<`: PyYAML's SafeLoader has no constructor for the merge tag.
    Merge(Mark),
    Seq(Vec<P>, Mark),
    /// Flat key, value, key, value, ...
    Map(Vec<P>, Mark),
}

enum Frame {
    Seq(Vec<P>, Mark, usize),
    Map(Vec<P>, Mark, usize),
}

#[derive(Default)]
struct Builder {
    stack: Vec<Frame>,
    root: Option<P>,
    anchors: HashMap<usize, P>,
    docs: usize,
    err: Option<(String, Mark)>,
}

fn mk(m: Marker) -> Mark {
    Mark { line: m.line(), col: m.col() + 1 }
}

impl Builder {
    fn add(&mut self, p: P, anchor: usize) {
        if anchor != 0 {
            self.anchors.insert(anchor, p.clone());
        }
        match self.stack.last_mut() {
            Some(Frame::Seq(v, _, _)) | Some(Frame::Map(v, _, _)) => v.push(p),
            None => self.root = Some(p),
        }
    }
}

impl MarkedEventReceiver for Builder {
    fn on_event(&mut self, ev: Event, marker: Marker) {
        let mark = mk(marker);
        match ev {
            Event::DocumentStart => self.docs += 1,
            Event::Scalar(text, style, anchor, tag) => {
                let p = match resolve_scalar(&text, style, tag.as_ref(), mark) {
                    Ok(p) => p,
                    Err(e) => {
                        self.err.get_or_insert((e, mark));
                        P::Scalar(Node { kind: NodeKind::Null, mark })
                    }
                };
                self.add(p, anchor);
            }
            Event::Alias(id) => match self.anchors.get(&id).cloned() {
                Some(p) => self.add(p, 0),
                None => {
                    self.err.get_or_insert(("found undefined alias".into(), mark));
                }
            },
            Event::SequenceStart(a, _) => self.stack.push(Frame::Seq(Vec::new(), mark, a)),
            Event::MappingStart(a, _) => self.stack.push(Frame::Map(Vec::new(), mark, a)),
            Event::SequenceEnd => {
                if let Some(Frame::Seq(v, m, a)) = self.stack.pop() {
                    self.add(P::Seq(v, m), a);
                }
            }
            Event::MappingEnd => {
                if let Some(Frame::Map(v, m, a)) = self.stack.pop() {
                    self.add(P::Map(v, m), a);
                }
            }
            _ => {}
        }
    }
}

struct Res {
    bool_: Regex,
    float: Regex,
    int: Regex,
    null: Regex,
    ts_date: Regex,
    ts_dt: Regex,
}

fn res() -> &'static Res {
    static R: OnceLock<Res> = OnceLock::new();
    R.get_or_init(|| Res {
        bool_: Regex::new(r"^(?:yes|Yes|YES|no|No|NO|true|True|TRUE|false|False|FALSE|on|On|ON|off|Off|OFF)$").unwrap(),
        float: Regex::new(r"^(?:[-+]?(?:[0-9][0-9_]*)\.[0-9_]*(?:[eE][-+][0-9]+)?|\.[0-9][0-9_]*(?:[eE][-+][0-9]+)?|[-+]?[0-9][0-9_]*(?::[0-5]?[0-9])+\.[0-9_]*|[-+]?\.(?:inf|Inf|INF)|\.(?:nan|NaN|NAN))$").unwrap(),
        int: Regex::new(r"^(?:[-+]?0b[0-1_]+|[-+]?0[0-7_]+|[-+]?(?:0|[1-9][0-9_]*)|[-+]?0x[0-9a-fA-F_]+|[-+]?[1-9][0-9_]*(?::[0-5]?[0-9])+)$").unwrap(),
        null: Regex::new(r"^(?:~|null|Null|NULL|)$").unwrap(),
        ts_date: Regex::new(r"^[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]$").unwrap(),
        ts_dt: Regex::new(r"^[0-9][0-9][0-9][0-9]-[0-9][0-9]?-[0-9][0-9]?(?:[Tt]|[ \t]+)[0-9][0-9]?:[0-9][0-9]:[0-9][0-9](?:\.[0-9]*)?(?:[ \t]*(?:Z|[-+][0-9][0-9]?(?::[0-9][0-9])?))?$").unwrap(),
    })
}

fn construct_int(text: &str) -> Option<i64> {
    let mut v: String = text.replace('_', "");
    let mut sign = 1i64;
    if v.starts_with('-') {
        sign = -1;
    }
    if v.starts_with('+') || v.starts_with('-') {
        v.remove(0);
    }
    let n = if v == "0" {
        0
    } else if let Some(r) = v.strip_prefix("0b") {
        i64::from_str_radix(r, 2).ok()?
    } else if let Some(r) = v.strip_prefix("0x") {
        i64::from_str_radix(r, 16).ok()?
    } else if v.starts_with('0') {
        i64::from_str_radix(&v, 8).ok()?
    } else if v.contains(':') {
        let mut acc = 0i64;
        let mut base = 1i64;
        for part in v.split(':').rev() {
            acc += part.parse::<i64>().ok()? * base;
            base *= 60;
        }
        acc
    } else {
        v.parse::<i64>().ok()?
    };
    Some(sign * n)
}

fn construct_float(text: &str) -> Option<f64> {
    let mut v = text.replace('_', "").to_lowercase();
    let mut sign = 1.0;
    if v.starts_with('-') {
        sign = -1.0;
    }
    if v.starts_with('+') || v.starts_with('-') {
        v.remove(0);
    }
    if v == ".inf" {
        return Some(sign * f64::INFINITY);
    }
    if v == ".nan" {
        return Some(f64::NAN);
    }
    if v.contains(':') {
        let mut acc = 0.0;
        let mut base = 1.0;
        for part in v.split(':').rev() {
            acc += part.parse::<f64>().ok()? * base;
            base *= 60.0;
        }
        return Some(sign * acc);
    }
    v.parse::<f64>().ok().map(|f| sign * f)
}

/// PyYAML implicit resolution of a plain scalar.
fn resolve_plain(text: &str, mark: Mark) -> P {
    let r = res();
    let kind = if r.bool_.is_match(text) {
        let l = text.to_lowercase();
        NodeKind::Bool(matches!(l.as_str(), "yes" | "true" | "on"))
    } else if r.float.is_match(text) && construct_float(text).is_some() {
        NodeKind::Float(construct_float(text).unwrap())
    } else if r.int.is_match(text) && construct_int(text).is_some() {
        NodeKind::Int(construct_int(text).unwrap())
    } else if text == "<<" {
        return P::Merge(mark);
    } else if r.null.is_match(text) {
        NodeKind::Null
    } else if r.ts_date.is_match(text) {
        NodeKind::Date(text.to_string())
    } else if r.ts_dt.is_match(text) {
        NodeKind::DateTime(text.to_string())
    } else {
        NodeKind::Str(text.to_string())
    };
    P::Scalar(Node { kind, mark })
}

fn resolve_scalar(text: &str, style: TScalarStyle, tag: Option<&Tag>, mark: Mark) -> Result<P, String> {
    if let Some(t) = tag {
        let yaml_ns = t.handle == "tag:yaml.org,2002:" || t.handle == "!!";
        if !yaml_ns {
            return Err(format!("could not determine a constructor for the tag '{}{}'", t.handle, t.suffix));
        }
        let kind = match t.suffix.as_str() {
            "str" => NodeKind::Str(text.to_string()),
            "null" => NodeKind::Null,
            "bool" if res().bool_.is_match(text) => NodeKind::Bool(matches!(text.to_lowercase().as_str(), "yes" | "true" | "on")),
            "int" => NodeKind::Int(construct_int(text).ok_or_else(|| format!("invalid int {text:?}"))?),
            "float" => NodeKind::Float(construct_float(text).ok_or_else(|| format!("invalid float {text:?}"))?),
            "timestamp" => NodeKind::Date(text.to_string()),
            other => {
                return Err(format!("could not determine a constructor for the tag 'tag:yaml.org,2002:{other}'"));
            }
        };
        return Ok(P::Scalar(Node { kind, mark }));
    }
    if style == TScalarStyle::Plain {
        Ok(resolve_plain(text, mark))
    } else {
        Ok(P::Scalar(Node { kind: NodeKind::Str(text.to_string()), mark }))
    }
}

struct Ctx<'a> {
    name: &'a str,
}

impl Ctx<'_> {
    fn err(&self, msg: &str, mark: Mark) -> String {
        format!("{msg}\n  in \"{}\", line {}, column {}", self.name, mark.line, mark.col)
    }

    fn construct(&self, p: P) -> Result<Node, String> {
        match p {
            P::Scalar(n) => Ok(n),
            P::Merge(m) => Err(self.err("could not determine a constructor for the tag 'tag:yaml.org,2002:merge'", m)),
            P::Seq(items, mark) => {
                let v = items.into_iter().map(|i| self.construct(i)).collect::<Result<Vec<_>, _>>()?;
                Ok(Node { kind: NodeKind::Seq(v), mark })
            }
            P::Map(flat, mark) => {
                let mut pairs: Vec<(P, P)> = Vec::new();
                let mut it = flat.into_iter();
                while let (Some(k), Some(v)) = (it.next(), it.next()) {
                    pairs.push((k, v));
                }
                // keys first (duplicates are found here), then the values, as the Python loader does
                let mut seen: HashSet<Key> = HashSet::new();
                let mut keys: Vec<Key> = Vec::new();
                for (k, _) in &pairs {
                    let kn = match k {
                        P::Scalar(n) => n.clone(),
                        P::Merge(m) => {
                            return Err(self.err("could not determine a constructor for the tag 'tag:yaml.org,2002:merge'", *m));
                        }
                        P::Seq(_, m) | P::Map(_, m) => {
                            return Err(self.err("found unhashable key", *m));
                        }
                    };
                    let key = Key(kn.clone());
                    if !seen.insert(key.clone()) {
                        return Err(self.err(&format!("duplicate key {}", kn.repr()), kn.mark));
                    }
                    keys.push(key);
                }
                let mut map: IndexMap<Key, Node> = IndexMap::new();
                for (key, (_, v)) in keys.into_iter().zip(pairs) {
                    map.insert(key, self.construct(v)?);
                }
                Ok(Node { kind: NodeKind::Map(map), mark })
            }
        }
    }
}

/// Parse YAML text. `name` is the stream name shown in error marks.
pub fn load_str(text: &str, name: &str) -> Result<Node, ConfigError> {
    let bad = |m: String| ConfigError(format!("config is not valid yaml: {m}"));
    let mut parser = Parser::new_from_str(text);
    let mut b = Builder::default();
    parser.load(&mut b, true).map_err(|e| bad(e.to_string()))?;
    let ctx = Ctx { name };
    if let Some((msg, mark)) = b.err.take() {
        return Err(bad(ctx.err(&msg, mark)));
    }
    if b.docs > 1 {
        return Err(bad("expected a single document in the stream".into()));
    }
    match b.root.take() {
        None => Ok(Node::new(NodeKind::Null)),
        Some(p) => ctx.construct(p).map_err(bad),
    }
}

/// Load a manifest file (yaml.safe_load semantics, duplicate keys rejected).
pub fn load_doc(path: &Path) -> Result<Node, ConfigError> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ConfigError(format!("config not found: {}", path.display())));
        }
        Err(e) => return Err(ConfigError(format!("config is not readable: {}: {e}", path.display()))),
    };
    let text = String::from_utf8(bytes)
        .map_err(|e| ConfigError(format!("config is not valid yaml: unacceptable character: {e}")))?;
    load_str(&text, &path.to_string_lossy())
}
