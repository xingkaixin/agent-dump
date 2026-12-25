use ratatui::{
    style::{Color, Modifier, Style},
    text::Span,
};
use std::ops::Deref;
use std::sync::atomic::{AtomicU8, Ordering};

pub struct Palette {
    pub base: Style,
    pub side: Color,
    pub bar: Color,
    pub line: Color,
    pub dim: Color,
    pub accent: Color,
    pub selection: Color,
    pub passive: Color,
    pub hit: Color,
    pub error: Color,
}

const UNSET: u8 = 0;
const DARK_MODE: u8 = 1;
const LIGHT_MODE: u8 = 2;

static MODE: AtomicU8 = AtomicU8::new(UNSET);

const fn rgb(hex: u32) -> Color {
    let [_, r, g, b] = hex.to_be_bytes();
    Color::Rgb(r, g, b)
}

const fn pick(light: bool, dark: u32, bright: u32) -> Color {
    rgb(if light { bright } else { dark })
}

const fn palette(light: bool) -> Palette {
    Palette {
        base: Style::new()
            .fg(pick(light, 0xe0_e9_e5, 0x17_24_21))
            .bg(pick(light, 0x10_15_13, 0xfc_fd_fc)),
        side: pick(light, 0x15_1c_1a, 0xf1_f5_f3),
        bar: pick(light, 0x1b_24_21, 0xe9_ef_ec),
        line: pick(light, 0x35_43_3e, 0xc8_d4_ce),
        dim: pick(light, 0x9b_ad_a6, 0x51_64_5e),
        accent: pick(light, 0x72_e6_bd, 0x00_6b_54),
        selection: pick(light, 0x20_44_3a, 0xd4_ee_e3),
        passive: pick(light, 0x24_31_2d, 0xe3_eb_e7),
        hit: pick(light, 0xf2_c4_7a, 0x87_4b_00),
        error: pick(light, 0xff_91_8e, 0x00b8_3132),
    }
}

const DARK: Palette = palette(false);
const LIGHT: Palette = palette(true);

pub struct Theme;

pub static UI: Theme = Theme;

impl Deref for Theme {
    type Target = Palette;

    fn deref(&self) -> &Self::Target {
        let light = match MODE.load(Ordering::Relaxed) {
            LIGHT_MODE => true,
            DARK_MODE => false,
            _ => env_is_light(),
        };
        if light { &LIGHT } else { &DARK }
    }
}

#[cfg(any(unix, test))]
const PROBE_TOTAL_TIMEOUT: std::time::Duration =
    std::time::Duration::from_millis(80);

pub fn detect() {
    let light = env_colorfgbg()
        .or_else(probe_terminal_light)
        .unwrap_or(false);
    MODE.store(
        if light { LIGHT_MODE } else { DARK_MODE },
        Ordering::Relaxed,
    );
}

fn env_colorfgbg() -> Option<bool> {
    std::env::var("COLORFGBG")
        .ok()
        .and_then(|value| parse_colorfgbg_opt(&value))
}

fn env_is_light() -> bool {
    env_colorfgbg().unwrap_or(false)
}

fn parse_colorfgbg_opt(value: &str) -> Option<bool> {
    value
        .rsplit(';')
        .next()
        .and_then(|bg| bg.trim().parse::<u8>().ok())
        .map(|bg| matches!(bg, 7 | 15))
}

#[cfg(test)]
fn parse_colorfgbg(value: &str) -> bool {
    parse_colorfgbg_opt(value).unwrap_or(false)
}

#[cfg(any(unix, test))]
const fn is_light_rgb(r: u32, g: u32, b: u32) -> bool {
    // Perceived luma (ITU-R BT.601) against 0.5 on 16-bit channels (0..=65535).
    299 * r + 587 * g + 114 * b > 32_767_500
}

#[cfg(any(unix, test))]
fn parse_hex_channel(part: &str) -> Option<u32> {
    if part.is_empty() || part.len() > 4 {
        return None;
    }
    let value = u32::from_str_radix(part, 16).ok()?;
    Some(match part.len() {
        1 => value * 0x1111,
        2 => value * 0x0101,
        3 => (value << 4) | (value >> 8),
        4 => value,
        _ => return None,
    })
}

#[cfg(any(unix, test))]
fn parse_color_spec(spec: &str) -> Option<(u32, u32, u32)> {
    let spec = spec.trim();
    if let Some(rest) = spec
        .strip_prefix("rgb:")
        .or_else(|| spec.strip_prefix("RGB:"))
        .or_else(|| spec.strip_prefix("rgba:"))
        .or_else(|| spec.strip_prefix("RGBA:"))
    {
        let mut parts = rest.split('/');
        let r = parse_hex_channel(parts.next()?)?;
        let g = parse_hex_channel(parts.next()?)?;
        let b = parse_hex_channel(parts.next()?)?;
        return Some((r, g, b));
    }
    if let Some(hex) = spec.strip_prefix('#')
        && hex.len().is_multiple_of(3)
    {
        let step = hex.len() / 3;
        let r = parse_hex_channel(&hex[..step])?;
        let g = parse_hex_channel(&hex[step..2 * step])?;
        let b = parse_hex_channel(&hex[2 * step..])?;
        return Some((r, g, b));
    }
    None
}

#[cfg(any(unix, test))]
fn parse_osc11(buf: &[u8]) -> Option<bool> {
    let mut pos = 0;
    while pos + 5 <= buf.len() {
        if buf[pos..].starts_with(b"\x1b]11;") {
            let start = pos + 5;
            let mut end = start;
            while end < buf.len() {
                if buf[end] == b'\x07'
                    || (buf[end] == b'\x1b' && buf.get(end + 1) == Some(&b'\\'))
                {
                    let payload = std::str::from_utf8(&buf[start..end]).ok()?;
                    let (r, g, b) = parse_color_spec(payload)?;
                    return Some(is_light_rgb(r, g, b));
                }
                end += 1;
            }
            return None;
        }
        pos += 1;
    }
    None
}

#[cfg(any(unix, test))]
fn has_da1_end(buf: &[u8]) -> bool {
    let mut pos = 0;
    while pos + 1 < buf.len() {
        if buf[pos] == b'\x1b' && buf[pos + 1] == b'[' {
            let mut end = pos + 2;
            while end < buf.len() && (0x20..=0x3f).contains(&buf[end]) {
                end += 1;
            }
            if end < buf.len() {
                if buf[end] == b'c' {
                    return true;
                }
                pos = end + 1;
                continue;
            }
            return false;
        }
        pos += 1;
    }
    false
}

#[cfg(unix)]
fn probe_terminal_light() -> Option<bool> {
    use nix::{
        errno::Errno,
        poll::{PollFd, PollFlags, PollTimeout, poll},
        unistd,
    };
    use std::io::{self, IsTerminal, Write};
    use std::os::fd::AsFd;
    use std::time::{Duration, Instant};

    const QUERY: &[u8] = b"\x1b]11;?\x07\x1b[c";
    const TOTAL_TIMEOUT: Duration = PROBE_TOTAL_TIMEOUT;
    const TAIL_TIMEOUT: Duration = Duration::from_millis(20);
    const MAX_BYTES: usize = 256;

    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return None;
    }
    if std::env::var("TERM").is_ok_and(|term| term.eq_ignore_ascii_case("dumb"))
    {
        return None;
    }

    let mut stdout = io::stdout();
    stdout.write_all(QUERY).ok()?;
    stdout.flush().ok()?;

    let stdin = io::stdin();
    let fd = stdin.as_fd();
    let mut buf = Vec::with_capacity(64);
    let mut osc11 = None;
    let mut deadline = Instant::now() + TOTAL_TIMEOUT;

    while buf.len() < MAX_BYTES {
        let now = Instant::now();
        let Some(remaining) = deadline.checked_duration_since(now) else {
            break;
        };
        let timeout =
            PollTimeout::try_from(remaining).unwrap_or(PollTimeout::ZERO);
        let mut fds = [PollFd::new(fd, PollFlags::POLLIN)];
        match poll(&mut fds, timeout) {
            Ok(0) => break,
            Ok(_) => {}
            Err(Errno::EINTR) => continue,
            Err(_) => break,
        }
        if !fds[0]
            .revents()
            .is_some_and(|events| events.contains(PollFlags::POLLIN))
        {
            break;
        }
        // Byte-at-a-time reads leave input after DA1 for crossterm.
        let mut byte = [0u8; 1];
        match unistd::read(fd, &mut byte) {
            Ok(1) => buf.push(byte[0]),
            Err(Errno::EINTR) => continue,
            Ok(_) | Err(_) => break,
        }
        if osc11.is_none()
            && let Some(light) = parse_osc11(&buf)
        {
            osc11 = Some(light);
            deadline = deadline.min(Instant::now() + TAIL_TIMEOUT);
        }
        if has_da1_end(&buf) {
            break;
        }
    }

    osc11
}

#[cfg(not(unix))]
const fn probe_terminal_light() -> Option<bool> {
    None
}

pub fn dim() -> Style {
    Style::new().fg(UI.dim)
}

pub const fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

pub fn badge(label: &str, color: Color) -> Span<'static> {
    Span::styled(
        format!(" {label} "),
        bold().fg(color).add_modifier(Modifier::REVERSED),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        PROBE_TOTAL_TIMEOUT, has_da1_end, parse_colorfgbg, parse_colorfgbg_opt,
        parse_osc11,
    };
    use std::time::Duration;

    #[test]
    fn parses_osc11_light_and_dark_responses() {
        assert_eq!(
            parse_osc11(b"\x1b]11;rgb:ffff/ffff/ffff\x07\x1b[?62;22c"),
            Some(true)
        );
        assert_eq!(
            parse_osc11(b"\x1b]11;rgb:fdfd/f6f6/e3e3\x1b\\\x1b[?1;2c"),
            Some(true)
        );
        assert_eq!(
            parse_osc11(b"\x1b]11;rgb:1010/1515/1313\x1b\\\x1b[?62;22c"),
            Some(false)
        );
        assert_eq!(parse_osc11(b"\x1b]11;rgb:ff/ff/ff\x07"), Some(true));
        assert_eq!(parse_osc11(b"\x1b]11;rgb:f/f/f\x07"), Some(true));
        assert_eq!(
            parse_osc11(b"\x1b]11;rgba:ffff/ffff/ffff/ffff\x1b\\"),
            Some(true)
        );
        assert_eq!(parse_osc11(b"\x1b]11;#ffffff\x07"), Some(true));
        assert_eq!(parse_osc11(b"\x1b]11;#1e1e2e\x07"), Some(false));
        assert_eq!(parse_osc11(b"\x1b]11;rgb:ffff/ffff/ffff"), None);
        assert_eq!(parse_osc11(b"\x1b[?62;22c"), None);
    }

    #[test]
    fn detects_da1_terminator_without_tripping_on_hex_c() {
        assert!(!has_da1_end(b"\x1b]11;rgb:cccc/cccc/cccc\x07"));
        assert!(!has_da1_end(b"\x1b]11;rgb:cccc/cccc/cccc\x1b\\"));
        assert!(!has_da1_end(b"\x1b]11;rgb:cccc/cccc/cccc\x1b\\\x1b[?62;22"));
        assert!(has_da1_end(b"\x1b]11;rgb:cccc/cccc/cccc\x1b\\\x1b[?62;22c"));
        assert!(has_da1_end(b"\x1b[?1;2c"));
        assert!(!has_da1_end(b"ccc"));
    }

    #[test]
    fn parses_colorfgbg_fallback() {
        assert!(parse_colorfgbg("0;15"));
        assert!(parse_colorfgbg("0;default;7"));
        assert!(!parse_colorfgbg("15;0"));
        assert!(!parse_colorfgbg("default;default"));
        assert_eq!(parse_colorfgbg_opt("0;15"), Some(true));
        assert_eq!(parse_colorfgbg_opt("0;default;7"), Some(true));
        assert_eq!(parse_colorfgbg_opt("15;0"), Some(false));
        assert_eq!(parse_colorfgbg_opt("default;default"), None);
        assert_eq!(parse_colorfgbg_opt(""), None);
    }

    #[test]
    fn osc11_probe_timeout_is_tight() {
        assert!(PROBE_TOTAL_TIMEOUT <= Duration::from_millis(100));
        assert!(PROBE_TOTAL_TIMEOUT >= Duration::from_millis(50));
    }
}
