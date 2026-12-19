# Lucid Baseline Metrics (Pre-Rust Wave 1)

Captured: 2026-12-11 08:54:45 MSK

## Process Memory (`smaps_rollup`)

| PID | PPID | RSS (MB) | PSS (MB) | Private_Dirty (MB) | Anon (MB) | Elapsed | Command |
|---:|---:|---:|---:|---:|---:|---:|---|
| 7010 | 1 | 605.3 | 481.1 | 410.3 | 410.3 | `20:44` | `quickshell` |
| 7184 | 7010 | 36.7 | 20.1 | 16.4 | 16.4 | `20:41` | `/usr/bin/python3 ~/.config/quickshell/lucidprefs/bt-receive.py` |
| 7183 | 7010 | 34.8 | 18.5 | 15.0 | 15.0 | `20:41` | `/usr/bin/python3 ~/.config/quickshell/lucidprefs/bt-agent.py` |
| 7121 | 7010 | 12.5 | 2.8 | 1.4 | 1.4 | `20:41` | `/usr/bin/nmcli monitor` |
| 1211 | 1 | 10.3 | 2.6 | 1.4 | 1.4 | `32:18` | `/usr/bin/nmcli monitor` |
| 7054 | 7010 | 7.4 | 1.2 | 0.5 | 0.5 | `20:41` | `/usr/bin/pactl subscribe` |
| 7097 | 7010 | 6.6 | 1.2 | 0.7 | 0.7 | `20:41` | `udevadm monitor --udev --subsystem-match=usb/usb_device` |
| 1142 | 1 | 5.3 | 1.1 | 0.5 | 0.5 | `32:18` | `/usr/bin/pactl subscribe` |
| 1173 | 1 | 4.6 | 1.0 | 0.7 | 0.7 | `32:18` | `udevadm monitor --udev --subsystem-match=usb/usb_device` |
| 7050 | 7010 | 9.4 | 1.0 | 0.6 | 0.6 | `20:41` | `gsettings monitor org.gnome.desktop.interface icon-theme` |
| 1138 | 1 | 7.4 | 0.9 | 0.6 | 0.6 | `32:18` | `gsettings monitor org.gnome.desktop.interface icon-theme` |
| 7043 | 7010 | 8.4 | 0.8 | 0.5 | 0.5 | `20:41` | `gdbus monitor --system --dest org.freedesktop.login1 --object-path /org/freedesktop/login1/session/_31` |
| 1131 | 1 | 6.5 | 0.7 | 0.5 | 0.5 | `32:18` | `gdbus monitor --system --dest org.freedesktop.login1 --object-path /org/freedesktop/login1/session/_31` |
| 7094 | 7010 | 2.6 | 0.4 | 0.1 | 0.1 | `20:41` | `inotifywait -mq -e open,close --format %e /dev/video0 /dev/video1` |
| 1165 | 1 | 2.6 | 0.4 | 0.1 | 0.1 | `32:18` | `inotifywait -mq -e open,close --format %e /dev/video0 /dev/video1` |
| 7242 | 7010 | 2.2 | 0.2 | 0.2 | 0.2 | `20:41` | `/usr/bin/wl-paste --type image --watch sh -c cliphist store && echo 1` |
| 7243 | 7010 | 2.2 | 0.2 | 0.2 | 0.2 | `20:41` | `/usr/bin/wl-paste --type text --watch sh -c cliphist store && echo 1` |
| 1332 | 1 | 2.2 | 0.2 | 0.2 | 0.2 | `32:18` | `/usr/bin/wl-paste --type text --watch sh -c cliphist store && echo 1` |
| 1331 | 1 | 2.2 | 0.2 | 0.2 | 0.2 | `32:18` | `/usr/bin/wl-paste --type image --watch sh -c cliphist store && echo 1` |
| 677 | 1 | 2.2 | -0.0 | -0.0 | -0.0 | `32:23` | `/usr/bin/earlyoom -r 3600 -n -m 5 -s 5 --sort-by-rss --ignore-root-user --ignore (^|/)(init|systemd|Xorg|sshd|` |

## CLI Wall-Clock Latency (median of 5 runs)

| Command | Median (ms) | All runs (ms) | Exit |
|---|---:|---|---:|
| `python3 netinfo.py` | **73.6 ms** | `[72.3, 73.6, 78.4, 73.7, 72.6]` | 0 |
| `python3 storagetool.py volumes` | **53.7 ms** | `[53.4, 54.8, 52.4, 53.7, 54.3]` | 0 |
| `python3 lucid_palette.py --help` | **21.9 ms** | `[22.6, 21.6, 21.3, 22.3, 21.9]` | 0 |
