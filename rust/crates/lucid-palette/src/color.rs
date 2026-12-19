//! Pure sRGB/HLS/Material-3 tone and tint math (preserving exact Python float semantics).

#![forbid(unsafe_code)]

const TINT_TARGET: f64 = 0.13;
const ONE_THIRD: f64 = 1.0 / 3.0;
const TWO_THIRD: f64 = 2.0 / 3.0;
const ONE_SIXTH: f64 = 1.0 / 6.0;

const HUE_NAMES: [(f64, &str); 14] = [
    (15.0, "red"),
    (40.0, "orange"),
    (62.0, "amber"),
    (85.0, "olive"),
    (160.0, "green"),
    (188.0, "teal"),
    (205.0, "cyan"),
    (225.0, "blue"),
    (250.0, "indigo"),
    (280.0, "violet"),
    (315.0, "purple"),
    (340.0, "magenta"),
    (352.0, "pink"),
    (361.0, "red"),
];

#[inline]
pub(crate) fn py_min(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}

#[inline]
pub(crate) fn py_max(a: f64, b: f64) -> f64 {
    if b > a { b } else { a }
}

#[inline]
fn lin(c: f64) -> f64 {
    lucid_core::srgb_to_linear(c)
}

#[inline]
fn gam(c: f64) -> f64 {
    let c = py_max(0.0, py_min(1.0, c));
    let v = if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    py_max(0.0, py_min(1.0, v))
}

#[inline]
fn hex_nibble(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0,
    }
}

/// Parse `#rrggbb`, `rrggbb`, or `#rgb` into `(r, g, b)` floats in `0.0..=1.0`.
pub fn parse_hex(h: &str) -> Result<(f64, f64, f64), String> {
    let trimmed = h.trim().trim_start_matches('#');
    let bytes = trimmed.as_bytes();
    if bytes.len() == 6 && bytes.iter().all(u8::is_ascii_hexdigit) {
        let r = f64::from((hex_nibble(bytes[0]) << 4) | hex_nibble(bytes[1])) / 255.0;
        let g = f64::from((hex_nibble(bytes[2]) << 4) | hex_nibble(bytes[3])) / 255.0;
        let b = f64::from((hex_nibble(bytes[4]) << 4) | hex_nibble(bytes[5])) / 255.0;
        return Ok((r, g, b));
    }
    let expanded: String = if trimmed.chars().count() == 3 {
        let mut s = String::with_capacity(6);
        for ch in trimmed.chars() {
            s.push(ch);
            s.push(ch);
        }
        s
    } else {
        trimmed.chars().take(6).collect()
    };
    if expanded.len() != 6 || !expanded.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("invalid hex color: {expanded:?}"));
    }
    let eb = expanded.as_bytes();
    let r = f64::from((hex_nibble(eb[0]) << 4) | hex_nibble(eb[1])) / 255.0;
    let g = f64::from((hex_nibble(eb[2]) << 4) | hex_nibble(eb[3])) / 255.0;
    let b = f64::from((hex_nibble(eb[4]) << 4) | hex_nibble(eb[5])) / 255.0;
    Ok((r, g, b))
}

#[inline]
pub(crate) fn hx_triple(c: (f64, f64, f64)) -> String {
    // Match Python's `round()` banker's rounding (ties-to-even).
    let r = (c.0 * 255.0).round_ties_even() as i64;
    let g = (c.1 * 255.0).round_ties_even() as i64;
    let b = (c.2 * 255.0).round_ties_even() as i64;
    format!("#{r:02x}{g:02x}{b:02x}")
}

#[inline]
fn y_lum(c: (f64, f64, f64)) -> f64 {
    0.2126 * lin(c.0) + 0.7152 * lin(c.1) + 0.0722 * lin(c.2)
}

#[inline]
pub(crate) fn tone_rgb(c: (f64, f64, f64)) -> f64 {
    let y = y_lum(c);
    if y <= 0.008856 {
        y * 903.2963
    } else {
        116.0 * y.powf(ONE_THIRD) - 16.0
    }
}

#[inline]
fn y_at(t: f64) -> f64 {
    if t <= 8.0 {
        t / 903.2963
    } else {
        ((t + 16.0) / 116.0).powi(3)
    }
}

pub(crate) fn at_tone_rgb(c: (f64, f64, f64), t: f64) -> (f64, f64, f64) {
    let target = y_at(py_max(0.0, py_min(100.0, t)));
    let y = y_lum(c);
    if y <= 0.0 {
        let g = gam(target);
        return (g, g, g);
    }
    let scale = target / y;
    let mut l0 = lin(c.0) * scale;
    let mut l1 = lin(c.1) * scale;
    let mut l2 = lin(c.2) * scale;
    let peak = py_max(l0, py_max(l1, l2));
    if peak > 1.0 {
        l0 /= peak;
        l1 /= peak;
        l2 /= peak;
        let yb = 0.2126 * l0 + 0.7152 * l1 + 0.0722 * l2;
        let w = if yb >= 1.0 {
            0.0
        } else {
            py_max(0.0, py_min(1.0, (target - yb) / (1.0 - yb)))
        };
        l0 += (1.0 - l0) * w;
        l1 += (1.0 - l1) * w;
        l2 += (1.0 - l2) * w;
    }
    (gam(l0), gam(l1), gam(l2))
}

#[inline]
fn py_mod_1(x: f64) -> f64 {
    let mut r = x % 1.0;
    if r < 0.0 {
        r += 1.0;
    }
    if r == 1.0 {
        r = 0.0;
    }
    r
}

pub(crate) fn colorsys_rgb_to_hls(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let maxc = py_max(r, py_max(g, b));
    let minc = py_min(r, py_min(g, b));
    let sumc = maxc + minc;
    let rangec = maxc - minc;
    let l = sumc / 2.0;
    if minc == maxc {
        return (0.0, l, 0.0);
    }
    let s = if l <= 0.5 {
        rangec / sumc
    } else {
        rangec / (2.0 - maxc - minc)
    };
    let rc = (maxc - r) / rangec;
    let gc = (maxc - g) / rangec;
    let bc = (maxc - b) / rangec;
    let h = if r == maxc {
        bc - gc
    } else if g == maxc {
        2.0 + rc - bc
    } else {
        4.0 + gc - rc
    };
    (py_mod_1(h / 6.0), l, s)
}

#[inline]
fn hls_v(m1: f64, m2: f64, hue: f64) -> f64 {
    let hue = py_mod_1(hue);
    if hue < ONE_SIXTH {
        m1 + (m2 - m1) * hue * 6.0
    } else if hue < 0.5 {
        m2
    } else if hue < TWO_THIRD {
        m1 + (m2 - m1) * (TWO_THIRD - hue) * 6.0
    } else {
        m1
    }
}

pub(crate) fn colorsys_hls_to_rgb(h: f64, l: f64, s: f64) -> (f64, f64, f64) {
    if s == 0.0 {
        return (l, l, l);
    }
    let m2 = if l <= 0.5 {
        l * (1.0 + s)
    } else {
        l + s - (l * s)
    };
    let m1 = 2.0 * l - m2;
    (
        hls_v(m1, m2, h + ONE_THIRD),
        hls_v(m1, m2, h),
        hls_v(m1, m2, h - ONE_THIRD),
    )
}

#[inline]
pub(crate) fn hue_sat_rgb(c: (f64, f64, f64)) -> (f64, f64) {
    let (h, _, s) = colorsys_rgb_to_hls(c.0, c.1, c.2);
    (h * 360.0, s)
}

#[inline]
pub(crate) fn py_mod_360(x: f64) -> f64 {
    let mut r = x % 360.0;
    if r < 0.0 {
        r += 360.0;
    }
    if r == 360.0 {
        r = 0.0;
    }
    r
}

/// Compute CIE L* M3 tone (`0..=100`) of a hex color.
pub fn tone_hex(h: &str) -> Result<f64, String> {
    Ok(tone_rgb(parse_hex(h)?))
}

/// Re-tone a hex color to an exact M3 tone while preserving its hue.
pub fn at_tone_hex(h: &str, t: f64) -> Result<String, String> {
    Ok(hx_triple(at_tone_rgb(parse_hex(h)?, t)))
}

/// Return `(hue_degrees, saturation)` in HLS for a hex color.
pub fn hue_sat_hex(h: &str) -> Result<(f64, f64), String> {
    Ok(hue_sat_rgb(parse_hex(h)?))
}

/// Return shortest angular distance in degrees between two hex colors' hues.
pub fn hue_gap_hex(a: &str, b: &str) -> Result<f64, String> {
    let ha = hue_sat_rgb(parse_hex(a)?).0;
    let hb = hue_sat_rgb(parse_hex(b)?).0;
    let d = py_mod_360((ha - hb).abs());
    Ok(py_min(d, 360.0 - d))
}

/// Map hue degrees (`0..360`) to a human-readable color band name.
#[must_use]
pub fn hue_name(h: f64) -> &'static str {
    for &(edge, name) in &HUE_NAMES {
        if h < edge {
            return name;
        }
    }
    "red"
}

pub(crate) fn tint(c: (f64, f64, f64), k: f64, primary: (f64, f64, f64)) -> (f64, f64, f64) {
    let max_p = py_max(primary.0, py_max(primary.1, primary.2));
    let min_p = py_min(primary.0, py_min(primary.1, primary.2));
    if k <= 0.0 || max_p == min_p {
        return c;
    }
    let (h, _, s) = colorsys_rgb_to_hls(primary.0, primary.1, primary.2);
    let t = tone_rgb(c);
    let pure = at_tone_rgb(
        colorsys_hls_to_rgb(h, 0.55, py_max(0.55, py_min(1.0, s))),
        t,
    );
    let head = py_max(pure.0, py_max(pure.1, pure.2)) - py_min(pure.0, py_min(pure.1, pure.2));
    if head <= 0.001 {
        return c;
    }
    let f = py_min(1.0, k * TINT_TARGET / head);
    at_tone_rgb(
        (
            c.0 * (1.0 - f) + pure.0 * f,
            c.1 * (1.0 - f) + pure.1 * f,
            c.2 * (1.0 - f) + pure.2 * f,
        ),
        t,
    )
}

#[inline]
pub(crate) fn is_hex6(v: &str) -> bool {
    v.len() == 7 && v.starts_with('#') && v.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
}
