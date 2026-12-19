#!/usr/bin/env python3
"""Idempotent enforcer keeping Nautilus as the system folder opener and FileManager1 handler."""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

NAUTILUS_DESKTOP = "org.gnome.Nautilus.desktop"
MIMEAPPS_PATH = Path.home() / ".config" / "mimeapps.list"
APPS_DIR = Path.home() / ".local" / "share" / "applications"
LUMEN_DESKTOP = APPS_DIR / "lucid.lumen.desktop"
DBUS_SERVICES_DIR = Path.home() / ".local" / "share" / "dbus-1" / "services"
FILEMANAGER1_SERVICE = DBUS_SERVICES_DIR / "org.freedesktop.FileManager1.service"
LUCID_PORTAL_SERVICE = DBUS_SERVICES_DIR / "org.freedesktop.impl.portal.desktop.lucid.service"
LUCID_PORTAL_FILE = Path.home() / ".local" / "share" / "xdg-desktop-portal" / "portals" / "lucid.portal"
PORTAL_CONF = Path.home() / ".config" / "xdg-desktop-portal" / "hyprland-portals.conf"
OBSOLETE_DIR_ASSOCIATIONS = {"lucid.lumen.desktop", "com.system76.CosmicFiles.desktop"}


def atomic_write(path: Path, content: str, mode: int | None = None) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            f.write(content)
        if mode is not None:
            os.chmod(tmp_name, mode)
        elif path.exists():
            shutil.copymode(path, tmp_name)
        else:
            os.chmod(tmp_name, 0o644)
        os.replace(tmp_name, path)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def _update_ini_section_key(
    text: str,
    section: str,
    key: str,
    value: str | None,
) -> str:
    """Set or remove key in an INI section while preserving all other lines."""
    lines = text.splitlines(keepends=True)
    header = f"[{section}]"
    in_section = False
    section_found = False
    key_written = False
    out: list[str] = []

    def emit_key() -> None:
        nonlocal key_written
        if value is not None and not key_written:
            out.append(f"{key}={value}\n")
        key_written = True

    for line in lines:
        stripped = line.strip()
        if stripped.startswith("[") and stripped.endswith("]"):
            if in_section:
                emit_key()
                in_section = False
            if stripped == header:
                section_found = True
                in_section = True
            out.append(line)
            continue

        if in_section and "=" in line and not stripped.startswith(("#", ";")):
            k, _ = line.split("=", 1)
            if k.strip() == key:
                emit_key()
                continue

        out.append(line)

    if in_section:
        emit_key()
    elif not section_found and value is not None:
        if out and not out[-1].endswith("\n"):
            out[-1] += "\n"
        if out and out[-1].strip() != "":
            out.append("\n")
        out.append(f"{header}\n")
        out.append(f"{key}={value}\n")

    return "".join(out)


def _strip_obsolete_added_mime(text: str) -> str:
    """Remove Lumen and CosmicFiles from [Added Associations] inode/directory if present."""
    lines = text.splitlines(keepends=True)
    in_added = False
    out: list[str] = []
    for line in lines:
        stripped = line.strip()
        if stripped.startswith("[") and stripped.endswith("]"):
            in_added = stripped == "[Added Associations]"
            out.append(line)
            continue
        if in_added and stripped.startswith("inode/directory="):
            _, val = stripped.split("=", 1)
            entries = [e for e in val.split(";") if e and e not in OBSOLETE_DIR_ASSOCIATIONS]
            if entries:
                out.append(f"inode/directory={';'.join(entries)};\n")
            continue
        out.append(line)
    return "".join(out)


def _reload_dbus() -> None:
    if shutil.which("busctl"):
        subprocess.run(
            [
                "busctl",
                "--user",
                "call",
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "ReloadConfig",
            ],
            check=False,
            capture_output=True,
        )


def ensure_mimeapps(check_only: bool, dry_run: bool) -> bool:
    original = MIMEAPPS_PATH.read_text(encoding="utf-8") if MIMEAPPS_PATH.is_file() else ""
    updated = _update_ini_section_key(
        original, "Default Applications", "inode/directory", NAUTILUS_DESKTOP
    )
    updated = _strip_obsolete_added_mime(updated)
    if updated == original:
        return False
    if not check_only and not dry_run:
        atomic_write(MIMEAPPS_PATH, updated)
    return True


def ensure_lumen_desktop_clean(check_only: bool, dry_run: bool) -> bool:
    changed = False
    if LUMEN_DESKTOP.is_file():
        original = LUMEN_DESKTOP.read_text(encoding="utf-8")
        out_lines: list[str] = []
        for line in original.splitlines(keepends=True):
            if line.startswith("MimeType="):
                raw_val = line.split("=", 1)[1].strip()
                mimes = [m for m in raw_val.split(";") if m and m != "inode/directory"]
                if mimes:
                    out_lines.append(f"MimeType={';'.join(mimes)};\n")
                continue
            out_lines.append(line)
        updated = _update_ini_section_key("".join(out_lines), "Desktop Entry", "NoDisplay", "true")
        if updated != original:
            changed = True
            if not check_only and not dry_run:
                atomic_write(LUMEN_DESKTOP, updated)

    mimeinfo_cache = APPS_DIR / "mimeinfo.cache"
    cache_dirty = False
    if mimeinfo_cache.is_file():
        cache_txt = mimeinfo_cache.read_text(encoding="utf-8", errors="ignore")
        for line in cache_txt.splitlines():
            if line.startswith("inode/directory=") and "lucid.lumen.desktop" in line:
                cache_dirty = True
                break

    if (changed or cache_dirty) and not check_only and not dry_run:
        if shutil.which("update-desktop-database"):
            subprocess.run(
                ["update-desktop-database", "-q", str(APPS_DIR)],
                check=False,
                capture_output=True,
            )
    return changed or cache_dirty


def ensure_filemanager1_native(check_only: bool, dry_run: bool) -> bool:
    if not FILEMANAGER1_SERVICE.exists():
        return False
    if not check_only and not dry_run:
        FILEMANAGER1_SERVICE.unlink()
        _reload_dbus()
    return True


def ensure_portal_clean(check_only: bool, dry_run: bool) -> bool:
    changed = False
    for p in (LUCID_PORTAL_SERVICE, LUCID_PORTAL_FILE):
        if p.exists():
            changed = True
            if not check_only and not dry_run:
                p.unlink()

    original = PORTAL_CONF.read_text(encoding="utf-8") if PORTAL_CONF.is_file() else ""
    updated = original

    if "default=" not in updated:
        updated = _update_ini_section_key(updated, "preferred", "default", "hyprland;gtk")

    has_chooser = False
    needs_chooser_fix = False
    for line in updated.splitlines():
        s = line.strip()
        if s.startswith("org.freedesktop.impl.portal.FileChooser="):
            has_chooser = True
            val = s.split("=", 1)[1]
            if "lucid" in [x.strip() for x in val.split(";") if x.strip()]:
                needs_chooser_fix = True

    if not has_chooser or needs_chooser_fix:
        updated = _update_ini_section_key(
            updated, "preferred", "org.freedesktop.impl.portal.FileChooser", "gtk"
        )

    if updated != original:
        changed = True
        if not check_only and not dry_run:
            atomic_write(PORTAL_CONF, updated)

    if changed and not check_only and not dry_run:
        subprocess.run(
            ["pkill", "-u", str(os.getuid()), "-f", r"lucidlumen/holdname\.py"],
            check=False,
            capture_output=True,
        )
        _reload_dbus()
        if shutil.which("systemctl"):
            subprocess.run(
                ["systemctl", "--user", "try-restart", "xdg-desktop-portal.service"],
                check=False,
                capture_output=True,
            )
    return changed


def ensure_nautilus(check_only: bool = False, dry_run: bool = False) -> list[str]:
    """Ensure all Nautilus folder-opening and portal settings are intact."""
    changed: list[str] = []
    if ensure_mimeapps(check_only, dry_run):
        changed.append("mimeapps.list")
    if ensure_lumen_desktop_clean(check_only, dry_run):
        changed.append("lucid.lumen.desktop")
    if ensure_filemanager1_native(check_only, dry_run):
        changed.append("org.freedesktop.FileManager1.service")
    if ensure_portal_clean(check_only, dry_run):
        changed.append("xdg-desktop-portal")
    return changed


def main() -> int:
    parser = argparse.ArgumentParser(description="Ensure Nautilus handles folder opening and portals.")
    parser.add_argument("--check", action="store_true", help="Exit 1 if any change is needed")
    parser.add_argument("--dry-run", action="store_true", help="Report needed changes without writing")
    parser.add_argument("--quiet", action="store_true", help="Suppress output when no changes are made")
    args = parser.parse_args()

    changed = ensure_nautilus(check_only=args.check, dry_run=args.dry_run)
    if changed:
        action = "NEEDS-UPDATE" if (args.check or args.dry_run) else "UPDATED"
        print(f"{action}: {', '.join(changed)}")
    elif not args.quiet:
        print("Nautilus integration already configured.")

    if args.check and changed:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
