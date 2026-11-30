//! A minimal RFB 3.8 client: connect, VNC-authenticate, send keys and pointer events, grab the framebuffer.
//!
//! Built for the hypervisor-level VNC server of a VM (Virtualization.framework, started by `tart run
//! --vnc-experimental`): it offers security type 2 (VNC authentication, DES challenge) and raw encoding is all we
//! ask for. The password only ever lives in memory here: it is never part of an error or a debug print.
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use des::cipher::{BlockEncrypt, KeyInit};
use des::Des;

use crate::{Error, Result};

const IO_TIMEOUT: Duration = Duration::from_secs(20);

pub const KS_SHIFT: u32 = 0xffe1;
pub const KS_CTRL: u32 = 0xffe3;
// Apple's hypervisor VNC server follows the Remote Desktop convention, found by trying them: Alt_L is Command
// (Super_L does nothing), Meta_L is Option (it types dead-key characters like a held Option key).
pub const KS_ALT: u32 = 0xffe7;
pub const KS_CMD: u32 = 0xffe9;

/// A modifier key of a chord.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Modifier {
    Cmd,
    Ctrl,
    Alt,
    Shift,
}

impl Modifier {
    pub fn keysym(self) -> u32 {
        match self {
            Modifier::Cmd => KS_CMD,
            Modifier::Ctrl => KS_CTRL,
            Modifier::Alt => KS_ALT,
            Modifier::Shift => KS_SHIFT,
        }
    }
}

/// One key with its modifiers: `cmd+a`, `enter`, `shift+tab`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chord {
    pub mods: Vec<Modifier>,
    pub keysym: u32,
}

fn named_key(n: &str) -> Option<u32> {
    Some(match n {
        "enter" | "return" => 0xff0d,
        "tab" => 0xff09,
        "esc" | "escape" => 0xff1b,
        "space" => 0x20,
        "backspace" => 0xff08,
        "delete" | "del" => 0xffff,
        "up" => 0xff52,
        "down" => 0xff54,
        "left" => 0xff51,
        "right" => 0xff53,
        "home" => 0xff50,
        "end" => 0xff57,
        "pageup" => 0xff55,
        "pagedown" => 0xff56,
        _ => {
            let f = n.strip_prefix('f')?.parse::<u32>().ok().filter(|f| (1..=12).contains(f))?;
            0xffbd + f
        }
    })
}

/// Parse `cmd+a`, `enter`, `ctrl+alt+delete`. Modifiers: cmd, ctrl, alt (option), shift.
pub fn parse_chord(s: &str) -> std::result::Result<Chord, String> {
    let lower = s.trim().to_lowercase();
    if lower.is_empty() {
        return Err("empty key".into());
    }
    // `cmd++` or a lone `+`: the key itself is a plus
    let (mods_part, key) = if lower == "+" {
        ("", "+")
    } else if let Some(m) = lower.strip_suffix("++") {
        (m, "+")
    } else {
        match lower.rsplit_once('+') {
            Some((m, k)) => (m, k),
            None => ("", lower.as_str()),
        }
    };
    let mut mods = Vec::new();
    for m in mods_part.split('+').filter(|m| !m.is_empty()) {
        mods.push(match m {
            "cmd" | "command" | "super" => Modifier::Cmd,
            "ctrl" | "control" => Modifier::Ctrl,
            "alt" | "opt" | "option" => Modifier::Alt,
            "shift" => Modifier::Shift,
            other => return Err(format!("unknown modifier {other:?} (use cmd, ctrl, alt, shift)")),
        });
    }
    let keysym = if let Some(k) = named_key(key) {
        k
    } else {
        let mut cs = key.chars();
        match (cs.next(), cs.next()) {
            (Some(c), None) if (' '..='~').contains(&c) => c as u32,
            _ => {
                return Err(format!(
                    "unknown key {key:?} (a single character, or enter, tab, esc, space, backspace, delete, arrows, home, end, pageup, pagedown, f1 to f12)"
                ))
            }
        }
    };
    Ok(Chord { mods, keysym })
}

/// ASCII that needs Shift on a US layout.
fn needs_shift(c: char) -> bool {
    c.is_ascii_uppercase() || "~!@#$%^&*()_+{}|:\"<>?".contains(c)
}

pub struct Vnc {
    s: TcpStream,
    pub width: u16,
    pub height: u16,
    /// 4 bytes per pixel: B, G, R, unused.
    fb: Vec<u8>,
    pub name: String,
}

impl std::fmt::Debug for Vnc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Vnc({}x{})", self.width, self.height)
    }
}

fn io(what: &str, e: std::io::Error) -> Error {
    Error::msg(format!("vnc {what}: {e}"))
}

fn vnc_key(password: &str) -> [u8; 8] {
    // VNC auth: the first 8 bytes of the password, each byte bit-reversed, as the DES key
    let mut k = [0u8; 8];
    for (i, b) in password.bytes().take(8).enumerate() {
        k[i] = b.reverse_bits();
    }
    k
}

fn vnc_response(password: &str, challenge: &[u8; 16]) -> [u8; 16] {
    let des = Des::new(&vnc_key(password).into());
    let mut out = [0u8; 16];
    for (i, blk) in challenge.chunks(8).enumerate() {
        let mut b: des::cipher::generic_array::GenericArray<u8, _> = Default::default();
        b.copy_from_slice(blk);
        des.encrypt_block(&mut b);
        out[i * 8..i * 8 + 8].copy_from_slice(&b);
    }
    out
}

impl Vnc {
    pub fn connect(host: &str, port: u16, password: &str) -> Result<Vnc> {
        let addr = (host, port).to_socket_addrs().map_err(|e| io("resolve", e))?.next().ok_or_else(|| Error::msg("vnc: no address"))?;
        let s = TcpStream::connect_timeout(&addr, Duration::from_secs(10)).map_err(|e| io(&format!("connect {host}:{port}"), e))?;
        s.set_read_timeout(Some(IO_TIMEOUT)).ok();
        s.set_write_timeout(Some(IO_TIMEOUT)).ok();
        s.set_nodelay(true).ok();
        let mut v = Vnc { s, width: 0, height: 0, fb: Vec::new(), name: String::new() };
        v.handshake(password)?;
        Ok(v)
    }

    fn rd(&mut self, n: usize) -> Result<Vec<u8>> {
        let mut b = vec![0u8; n];
        self.s.read_exact(&mut b).map_err(|e| io("read", e))?;
        Ok(b)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.rd(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        let b = self.rd(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32> {
        let b = self.rd(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn wr(&mut self, b: &[u8]) -> Result<()> {
        self.s.write_all(b).map_err(|e| io("write", e))
    }

    fn handshake(&mut self, password: &str) -> Result<()> {
        let ver = self.rd(12)?;
        if !ver.starts_with(b"RFB ") {
            return Err(Error::msg("vnc: the server did not speak RFB"));
        }
        self.wr(b"RFB 003.008\n")?;
        let n = self.u8()? as usize;
        if n == 0 {
            let len = self.u32()? as usize;
            let why = String::from_utf8_lossy(&self.rd(len.min(512))?).into_owned();
            return Err(Error::msg(format!("vnc: server refused the connection: {why}")));
        }
        let types = self.rd(n)?;
        if types.contains(&2) {
            self.wr(&[2])?;
            let ch = self.rd(16)?;
            let mut c = [0u8; 16];
            c.copy_from_slice(&ch);
            let resp = vnc_response(password, &c);
            self.wr(&resp)?;
        } else if types.contains(&1) {
            self.wr(&[1])?;
        } else {
            return Err(Error::msg(format!("vnc: no supported security type (server offers {types:?}, we speak 1 and 2)")));
        }
        if self.u32()? != 0 {
            let len = self.u32().unwrap_or(0) as usize;
            let why = self.rd(len.min(256)).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
            return Err(Error::msg(format!("vnc: authentication failed ({why}); the saved VNC password may be stale, restart the machine")));
        }
        self.wr(&[1])?; // ClientInit: shared
        self.width = self.u16()?;
        self.height = self.u16()?;
        let _server_pf = self.rd(16)?;
        let nl = self.u32()? as usize;
        self.name = String::from_utf8_lossy(&self.rd(nl.min(1024))?).into_owned();
        // 32 bpp, depth 24, little endian, true colour, R<<16 G<<8 B: memory order B G R X
        let mut pf = vec![0u8, 0, 0, 0, 32, 24, 0, 1];
        pf.extend(255u16.to_be_bytes());
        pf.extend(255u16.to_be_bytes());
        pf.extend(255u16.to_be_bytes());
        pf.extend([16, 8, 0, 0, 0, 0]);
        self.wr(&pf)?;
        // Raw, plus the pseudo-encodings Apple's server wants a client to understand (it logs that it cannot
        // support clients without them, and the VM's tart process went down on connect without them)
        let encs = [0i32, -239, -223, -308];
        let mut enc = vec![2u8, 0];
        enc.extend((encs.len() as u16).to_be_bytes());
        for e in encs {
            enc.extend(e.to_be_bytes());
        }
        self.wr(&enc)?;
        self.fb = vec![0u8; self.width as usize * self.height as usize * 4];
        Ok(())
    }

    fn resize(&mut self, w: usize, h: usize) {
        self.width = w as u16;
        self.height = h as u16;
        self.fb = vec![0u8; w * h * 4];
    }

    /// Ask for the whole screen and read until it has arrived. A resize announced in the reply (the guest switches
    /// from the boot size to its desktop size after login) makes the first frame empty: ask again.
    pub fn refresh(&mut self) -> Result<()> {
        for _ in 0..4 {
            if !self.refresh_once()? {
                return Ok(());
            }
        }
        Ok(())
    }

    /// True when the screen was resized by the reply.
    fn refresh_once(&mut self) -> Result<bool> {
        let size = (self.width, self.height);
        let mut req = vec![3u8, 0];
        for v in [0u16, 0, self.width, self.height] {
            req.extend(v.to_be_bytes());
        }
        self.wr(&req)?;
        loop {
            match self.u8()? {
                0 => {
                    self.rd(1)?;
                    let n = self.u16()?;
                    for _ in 0..n {
                        let (x, y, w, h) = (self.u16()? as usize, self.u16()? as usize, self.u16()? as usize, self.u16()? as usize);
                        let enc = self.u32()? as i32;
                        match enc {
                            0 => {}
                            // Cursor: pixels and a bitmask, not part of the screen
                            -239 => {
                                self.rd(w * h * 4 + w.div_ceil(8) * h)?;
                                continue;
                            }
                            // DesktopSize: the screen was resized
                            -223 => {
                                self.resize(w, h);
                                continue;
                            }
                            // ExtendedDesktopSize: screen list follows; y is the status (0 = ok)
                            -308 => {
                                let n = self.u8()? as usize;
                                self.rd(3 + n * 16)?;
                                if y == 0 {
                                    self.resize(w, h);
                                }
                                continue;
                            }
                            other => return Err(Error::msg(format!("vnc: server sent encoding {other}, which this client does not read"))),
                        }
                        let data = self.rd(w * h * 4)?;
                        let stride = self.width as usize * 4;
                        for row in 0..h {
                            if y + row >= self.height as usize || x + w > self.width as usize {
                                break;
                            }
                            let dst = (y + row) * stride + x * 4;
                            self.fb[dst..dst + w * 4].copy_from_slice(&data[row * w * 4..(row + 1) * w * 4]);
                        }
                    }
                    return Ok((self.width, self.height) != size);
                }
                1 => {
                    self.rd(1)?;
                    self.u16()?;
                    let n = self.u16()? as usize;
                    self.rd(n * 6)?;
                }
                2 => {}
                3 => {
                    self.rd(3)?;
                    let n = self.u32()? as usize;
                    self.rd(n.min(1 << 20))?;
                }
                t => return Err(Error::msg(format!("vnc: unexpected server message {t}"))),
            }
        }
    }

    /// The current screen as PNG (a fresh full update first).
    pub fn screenshot_png(&mut self) -> Result<Vec<u8>> {
        self.refresh()?;
        let mut rgb = Vec::with_capacity(self.fb.len() / 4 * 3);
        for p in self.fb.chunks_exact(4) {
            rgb.extend([p[2], p[1], p[0]]);
        }
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, self.width as u32, self.height as u32);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().map_err(|e| Error::msg(format!("png: {e}")))?;
            w.write_image_data(&rgb).map_err(|e| Error::msg(format!("png: {e}")))?;
        }
        Ok(out)
    }

    pub fn key_event(&mut self, keysym: u32, down: bool) -> Result<()> {
        let mut m = vec![4u8, down as u8, 0, 0];
        m.extend(keysym.to_be_bytes());
        self.wr(&m)?;
        std::thread::sleep(Duration::from_millis(40));
        Ok(())
    }

    pub fn press(&mut self, c: &Chord) -> Result<()> {
        for m in &c.mods {
            self.key_event(m.keysym(), true)?;
        }
        self.key_event(c.keysym, true)?;
        self.key_event(c.keysym, false)?;
        for m in c.mods.iter().rev() {
            self.key_event(m.keysym(), false)?;
        }
        Ok(())
    }

    /// Type one printable ASCII character, holding Shift when a US keyboard would.
    pub fn type_char(&mut self, c: char) -> Result<()> {
        if !(' '..='~').contains(&c) {
            return Err(Error::msg("vnc: only printable ASCII can be typed"));
        }
        let shift = needs_shift(c);
        if shift {
            self.key_event(KS_SHIFT, true)?;
        }
        self.key_event(c as u32, true)?;
        self.key_event(c as u32, false)?;
        if shift {
            self.key_event(KS_SHIFT, false)?;
        }
        std::thread::sleep(Duration::from_millis(15));
        Ok(())
    }

    /// Type a string. On a bad character the error names its position, never the text.
    pub fn type_text(&mut self, s: &str) -> Result<()> {
        for (i, c) in s.chars().enumerate() {
            if !(' '..='~').contains(&c) {
                return Err(Error::msg(format!("vnc: character {} of the text is not printable ASCII", i + 1)));
            }
        }
        for c in s.chars() {
            self.type_char(c)?;
        }
        Ok(())
    }

    pub fn pointer(&mut self, x: u16, y: u16, buttons: u8) -> Result<()> {
        let mut m = vec![5u8, buttons];
        m.extend(x.to_be_bytes());
        m.extend(y.to_be_bytes());
        self.wr(&m)
    }

    /// Move, then click the left button.
    pub fn click(&mut self, x: u16, y: u16) -> Result<()> {
        let (x, y) = (x.min(self.width.saturating_sub(1)), y.min(self.height.saturating_sub(1)));
        self.pointer(x, y, 0)?;
        std::thread::sleep(Duration::from_millis(80));
        self.pointer(x, y, 1)?;
        std::thread::sleep(Duration::from_millis(60));
        self.pointer(x, y, 0)?;
        std::thread::sleep(Duration::from_millis(60));
        Ok(())
    }
}
