//! A QR code of a link as a PNG on the host: `qrencode` when it is installed, else the `qrcode` crate with a
//! small PNG writer (grayscale, stored deflate blocks). The link goes in on stdin, never argv.
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use qrcode::{Color, QrCode};

use crate::{Error, Result};

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    !c
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend((data.len() as u32).to_be_bytes());
    let mut body = kind.to_vec();
    body.extend(data);
    out.extend(&body);
    out.extend(crc32(&body).to_be_bytes());
}

/// An 8-bit grayscale PNG of `w` x `h` pixels (`px` is row-major, one byte each).
pub fn png_gray(w: u32, h: u32, px: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((w as usize + 1) * h as usize);
    for row in px.chunks(w as usize) {
        raw.push(0); // filter: none
        raw.extend(row);
    }
    let mut z = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65535).peekable();
    while let Some(b) = blocks.next() {
        z.push(u8::from(blocks.peek().is_none()));
        z.extend((b.len() as u16).to_le_bytes());
        z.extend((!(b.len() as u16)).to_le_bytes());
        z.extend(b);
    }
    z.extend(adler32(&raw).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend(w.to_be_bytes());
    ihdr.extend(h.to_be_bytes());
    ihdr.extend([8, 0, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn render(link: &str) -> Result<Vec<u8>> {
    let code = QrCode::new(link.as_bytes()).map_err(|e| Error::msg(format!("cannot make a QR code: {e}")))?;
    let (scale, quiet) = (10usize, 4usize);
    let n = code.width();
    let side = (n + 2 * quiet) * scale;
    let colors = code.to_colors();
    let mut px = vec![255u8; side * side];
    for y in 0..n {
        for x in 0..n {
            if colors[y * n + x] == Color::Dark {
                for dy in 0..scale {
                    let row = (y + quiet) * scale + dy;
                    let start = row * side + (x + quiet) * scale;
                    px[start..start + scale].fill(0);
                }
            }
        }
    }
    Ok(png_gray(side as u32, side as u32, &px))
}

/// Write the QR PNG of `link` to `path` (mode 0600).
pub fn write_png(link: &str, path: &Path) -> Result<()> {
    let tool = Command::new("qrencode").args(["-t", "PNG", "-s", "10", "-o"]).arg(path).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    if let Ok(mut c) = tool {
        if let Some(mut s) = c.stdin.take() {
            let _ = s.write_all(link.as_bytes());
        }
        if c.wait().is_ok_and(|s| s.success()) {
            return restrict(path);
        }
    }
    std::fs::write(path, render(link)?).map_err(|e| Error::msg(format!("cannot write {}: {e}", path.display())))?;
    restrict(path)
}

fn restrict(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|e| Error::msg(format!("cannot chmod {}: {e}", path.display())))
}
