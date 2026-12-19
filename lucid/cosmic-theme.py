#!/usr/bin/env python3
"""cosmic-theme.py <colours.json> — paints COSMIC apps (cosmic-files etc.) with
the Material 3 palette matugen made, the way a Pixel maps its roles:

    window            surface                 text on_surface
    content / cards   surface_container_low / surface_container
    controls          surface_container_high(est)
    selection         secondary_container     text on_secondary_container
    accent            primary                 text on_primary
    tonal buttons     secondary_container
    outlines          outline / outline_variant
    destructive       error

COSMIC apps read their theme from ~/.config/cosmic/com.system76.CosmicTheme.*,
one RON file per field, which cosmic-settings-daemon normally writes. Outside
the COSMIC desktop nothing does, so this writes them. Fields left out fall back
to COSMIC's defaults. Run by matugen as the post_hook of the "cosmic" template.
"""
import json
import sys
from pathlib import Path

CFG = Path.home() / ".config/cosmic"


def rgb(h):
    h = h.lstrip("#")
    return tuple(int(h[i:i + 2], 16) / 255 for i in (0, 2, 4))


def hexa(c, a=1.0):
    r, g, b = (round(max(0, min(1, x)) * 255) for x in c)
    return '"#%02x%02x%02x%02x"' % (r, g, b, round(a * 255))


def struct(c, a=1.0):
    """the plain palette form, for fields this COSMIC reads without hex support"""
    r, g, b = c
    return f"(red: {r:.6f}, green: {g:.6f}, blue: {b:.6f}, alpha: {a:.6f})"


def over(top, a, base):
    """top at opacity a laid over an opaque base: an M3 state layer"""
    return tuple(t * a + b * (1 - a) for t, b in zip(top, base))


def lum(c):
    def ch(x):
        return x / 12.92 if x <= 0.04045 else ((x + 0.055) / 1.055) ** 2.4
    r, g, b = map(ch, c)
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def component(base, on, *, base_a=1.0, sel=None, sel_on=None, focus, divider, border):
    """M3 states: hover 8%, pressed 12% of the content colour over the base"""
    solid = base_a > 0.001
    ref = base if solid else None
    hover = over(on, 0.08, base) if solid else on
    pressed = over(on, 0.12, base) if solid else on
    ha, pa = (1.0, 1.0) if solid else (0.08, 0.12)
    return "(\n" + "\n".join(f"    {k}: {v}," for k, v in [
        ("base", hexa(base, base_a)),
        ("hover", hexa(hover, ha)),
        ("pressed", hexa(pressed, pa)),
        ("selected", hexa(sel, 1.0) if sel else hexa(hover, ha)),
        ("selected_text", hexa(sel_on or focus)),
        ("focus", hexa(focus)),
        ("divider", hexa(divider)),
        ("on", hexa(on)),
        ("disabled", hexa(base, base_a * 0.5)),
        ("on_disabled", hexa(on, 0.38)),
        ("border", hexa(border)),
        ("disabled_border", hexa(border, 0.5)),
    ]) + "\n)"


def container(base, on, comp, divider, small):
    return "(\n" + "\n".join(f"    {k}: {v}," for k, v in [
        ("base", hexa(base)),
        ("component", comp.replace("\n", "\n    ")),
        ("divider", hexa(divider)),
        ("on", hexa(on)),
        ("small_widget", hexa(small, 0.25)),
    ]) + "\n)"


def build(c):
    k = {name: rgb(v) for name, v in c.items() if isinstance(v, str) and v.startswith("#")}
    dark = lum(k["surface"]) < 0.2
    on, onv = k["on_surface"], k["on_surface_variant"]
    pri, on_pri = k["primary"], k["on_primary"]
    sc, on_sc = k["secondary_container"], k["on_secondary_container"]
    div, outline = k["outline_variant"], k["outline"]
    err, on_err = k["error"], k["on_error"]
    # success / warning are not M3 roles; Google's own green and yellow, tuned per mode
    ok = rgb("#81c995" if dark else "#1e8e3e")
    warn = rgb("#fdd663" if dark else "#f9ab00")
    on_ok = rgb("#0d3a1c" if dark else "#ffffff")
    on_warn = rgb("#3d2e00")
    clear = (0.0, 0.0, 0.0)

    def comp(base, **kw):
        kw.setdefault("sel", sc)
        kw.setdefault("sel_on", on_sc)
        return component(base, kw.pop("on", on), focus=pri, divider=div, border=outline, **kw)

    def filled(base, fg):
        return component(base, fg, sel=over(fg, 0.08, base), sel_on=fg,
                         focus=pri, divider=div, border=base)

    t = {
        "name": '"Lucid Material 3"',
        "is_dark": "true" if dark else "false",
        "is_high_contrast": "false",
        "shade": hexa((0, 0, 0), 0.32),  # the M3 scrim
        "background": container(k["surface"], on, comp(k["surface_container_high"]), div, outline),
        "primary": container(k["surface_container_low"], on, comp(k["surface_container_high"]), div, outline),
        "secondary": container(k["surface_container"], on, comp(k["surface_container_highest"]), div, outline),
        "button": comp(sc, on=on_sc),
        "accent": filled(pri, on_pri),
        "accent_button": filled(pri, on_pri),
        "success": filled(ok, on_ok),
        "success_button": filled(ok, on_ok),
        "warning": filled(warn, on_warn),
        "warning_button": filled(warn, on_warn),
        "destructive": filled(err, on_err),
        "destructive_button": filled(err, on_err),
        "icon_button": comp(clear, on=onv, base_a=0.0),
        "list_button": comp(clear, base_a=0.0),
        "text_button": comp(clear, on=pri, base_a=0.0),
        "link_button": comp(clear, on=pri, base_a=0.0),
        "accent_text": f"Some({struct(pri)})",
        "control_tint": "None",
        "text_tint": "None",
        "window_hint": "None",
        # M3 shape scale: 4 / 12 / 16 / 28, pills for buttons
        "corner_radii": "(\n    radius_0: (0.0, 0.0, 0.0, 0.0),\n    radius_xs: (4.0, 4.0, 4.0, 4.0),\n"
                        "    radius_s: (12.0, 12.0, 12.0, 12.0),\n    radius_m: (16.0, 16.0, 16.0, 16.0),\n"
                        "    radius_l: (28.0, 28.0, 28.0, 28.0),\n    radius_xl: (160.0, 160.0, 160.0, 160.0),\n)",
    }
    for name in ("background", "primary", "secondary"):
        t["transparent_" + name] = t[name]
    return dark, t


def write(d, fields):
    d.mkdir(parents=True, exist_ok=True)
    for key, val in fields.items():
        tmp = d / (key + ".tmp")
        tmp.write_text(val)
        tmp.replace(d / key)


def main():
    colours = json.loads(Path(sys.argv[1]).expanduser().read_text())
    dark, theme = build(colours)
    # both slots get the palette, so whichever one an app reads is ours
    write(CFG / "com.system76.CosmicTheme.Dark/v1", theme)
    write(CFG / "com.system76.CosmicTheme.Light/v1", theme)
    write(CFG / "com.system76.CosmicTheme.Mode/v1",
          {"is_dark": "true" if dark else "false", "auto_switch": "false"})


if __name__ == "__main__":
    main()
