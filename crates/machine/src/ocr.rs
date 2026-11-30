//! Text on the VM's screen, read on the host with macOS Vision (`VNRecognizeTextRequest`).
//!
//! The Swift source is compiled once with `swiftc` into the host's cache dir (named by a hash of the source, so
//! an update recompiles) and fed the PNG on stdin. Coordinates come back in framebuffer pixels, origin top left,
//! which is what the VNC pointer takes: no scaling in between.
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

use crate::proc::{self, Spec};
use crate::{Error, Result};

const SOURCE: &str = include_str!("ocr.swift");

#[derive(Clone, Debug)]
pub struct Word {
    /// Char offsets of the word in the line text.
    pub start: usize,
    pub end: usize,
    /// x, y, w, h in pixels.
    pub rect: [f64; 4],
}

#[derive(Clone, Debug)]
pub struct Line {
    pub text: String,
    pub rect: [f64; 4],
    pub words: Vec<Word>,
}

#[derive(Clone, Debug)]
pub struct Screen {
    pub width: u32,
    pub height: u32,
    pub lines: Vec<Line>,
}

/// A match of a substring on screen.
#[derive(Clone, Debug)]
pub struct Hit {
    pub line: String,
    /// Center of the matched words, in pixels.
    pub x: f64,
    pub y: f64,
}

fn cache_dir() -> PathBuf {
    if let Some(d) = std::env::var("XDG_CACHE_HOME").ok().filter(|v| !v.is_empty()) {
        return PathBuf::from(d).join("herdr-declare");
    }
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("Library/Caches/herdr-declare")
}

fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

/// The compiled recognizer, built on first use.
pub fn binary() -> Result<PathBuf> {
    let dir = cache_dir();
    let bin = dir.join(format!("hd-ocr-{:016x}", fnv(SOURCE)));
    if bin.is_file() {
        return Ok(bin);
    }
    std::fs::create_dir_all(&dir).map_err(|e| Error::msg(format!("cannot create {}: {e}", dir.display())))?;
    let src = dir.join(format!("hd-ocr-{:016x}.swift", fnv(SOURCE)));
    std::fs::write(&src, SOURCE).map_err(|e| Error::msg(format!("cannot write {}: {e}", src.display())))?;
    let tmp = bin.with_extension("tmp");
    let argv: Vec<String> =
        ["swiftc", "-O", "-o", &tmp.to_string_lossy(), &src.to_string_lossy()].iter().map(|s| s.to_string()).collect();
    let o = proc::run(&Spec { argv: &argv, stdin: None, env: &[], timeout: Duration::from_secs(300) })
        .map_err(|e| Error::msg(format!("ocr: cannot run swiftc ({e}); the Xcode command line tools are needed to read the screen")))?;
    if !o.ok() {
        let e = o.err_str();
        let tail: Vec<&str> = e.trim().lines().collect();
        return Err(Error::msg(format!("ocr: swiftc failed: {}", tail[tail.len().saturating_sub(5)..].join(" | "))));
    }
    std::fs::rename(&tmp, &bin).map_err(|e| Error::msg(format!("ocr: {e}")))?;
    Ok(bin)
}

/// Recognize the text in a PNG.
pub fn read(png: &[u8]) -> Result<Screen> {
    let bin = binary()?;
    let argv = vec![bin.to_string_lossy().into_owned()];
    let o = proc::run(&Spec { argv: &argv, stdin: Some(png), env: &[], timeout: Duration::from_secs(60) })?;
    if !o.ok() {
        return Err(Error::msg(format!("ocr failed (rc {}): {}", o.code, o.err_str().trim())));
    }
    let v: Value = serde_json::from_slice(&o.stdout).map_err(|e| Error::msg(format!("ocr: bad output: {e}")))?;
    let rect = |b: &Value| -> [f64; 4] {
        let a = b.as_array().cloned().unwrap_or_default();
        [0, 1, 2, 3].map(|i| a.get(i).and_then(Value::as_f64).unwrap_or(0.0))
    };
    let lines = v["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| Line {
            text: l["text"].as_str().unwrap_or("").to_string(),
            rect: rect(&l["box"]),
            words: l["words"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|w| Word { start: w["s"].as_u64().unwrap_or(0) as usize, end: w["e"].as_u64().unwrap_or(0) as usize, rect: rect(&w["box"]) })
                .collect(),
        })
        .collect();
    Ok(Screen { width: v["width"].as_u64().unwrap_or(0) as u32, height: v["height"].as_u64().unwrap_or(0) as u32, lines })
}

impl Screen {
    /// The recognized lines, joined, for messages and logs.
    pub fn text(&self) -> String {
        self.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n")
    }

    /// Every match of `needle` in reading order, one per line, as the center of the words it covers. Case-insensitive;
    /// a substring of the line, or with `exact` the whole line (trimmed) equal to the needle.
    pub fn find_all(&self, needle: &str, exact: bool) -> Vec<Hit> {
        let needle = needle.trim();
        let n: Vec<char> = needle.to_lowercase().chars().collect();
        let mut out = Vec::new();
        if n.is_empty() {
            return out;
        }
        for l in &self.lines {
            let lower = l.text.to_lowercase();
            let h: Vec<char> = lower.chars().collect();
            let (a, b) = if exact {
                let t: Vec<char> = lower.trim().chars().collect();
                if t != n {
                    continue;
                }
                (0, h.len())
            } else {
                let Some(at) = h.windows(n.len()).position(|w| w == n.as_slice()) else { continue };
                (at, at + n.len())
            };
            let covered: Vec<&Word> = l.words.iter().filter(|w| w.start < b && w.end > a).collect();
            let rects: Vec<[f64; 4]> = if covered.is_empty() { vec![l.rect] } else { covered.iter().map(|w| w.rect).collect() };
            let x0 = rects.iter().map(|r| r[0]).fold(f64::MAX, f64::min);
            let x1 = rects.iter().map(|r| r[0] + r[2]).fold(f64::MIN, f64::max);
            let y0 = rects.iter().map(|r| r[1]).fold(f64::MAX, f64::min);
            let y1 = rects.iter().map(|r| r[1] + r[3]).fold(f64::MIN, f64::max);
            out.push(Hit { line: l.text.clone(), x: (x0 + x1) / 2.0, y: (y0 + y1) / 2.0 });
        }
        out
    }

    /// The first match of `needle` (case-insensitive substring), as the center of the words it covers.
    pub fn find(&self, needle: &str) -> Option<Hit> {
        self.find_all(needle, false).into_iter().next()
    }
}
