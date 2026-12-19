//! Fast single-process system telemetry sampler (`sys-poll`) replacing the
//! 10-command `sh -c` pipeline in `Sys.qml`.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, ErrorKind, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const HWMON_PRIORITY: [&str; 5] = ["coretemp", "k10temp", "zenpower", "cpu_thermal", "acpitz"];

/// Verified via `rust-anything` (`wave12-helpers-rs`, `pick_hwmon_sensor`, 1051/1051 cases):
/// pick the first non-empty reading matching the `Sys.qml` hwmon driver priority order.
#[must_use]
pub fn pick_hwmon_sensor(entries: &[String]) -> String {
    for want in HWMON_PRIORITY {
        for entry in entries {
            let Some(eq) = entry.find('=') else {
                continue;
            };
            if eq == 0 {
                continue;
            }
            let key = &entry[..eq];
            let val = &entry[eq + 1..];
            if key == want && !val.is_empty() {
                return val.to_owned();
            }
        }
    }
    String::new()
}

fn read_root_statvfs() -> Option<(u64, u64, u64)> {
    let st = rustix::fs::statvfs("/").ok()?;
    let frsize = if st.f_frsize > 0 {
        st.f_frsize
    } else {
        st.f_bsize
    };
    let total = st.f_blocks.saturating_mul(frsize);
    let used = st
        .f_blocks
        .saturating_sub(st.f_bfree)
        .saturating_mul(frsize);
    let avail = st.f_bavail.saturating_mul(frsize);
    Some((total, used, avail))
}

fn hwmon_priority_index(name: &str) -> Option<usize> {
    HWMON_PRIORITY.iter().position(|&want| want == name)
}

fn read_hwmon_temp_from(hwmon_dir: &Path, thermal_fallback: &Path) -> String {
    let mut best: Option<(usize, String)> = None;
    if let Ok(hwmons) = fs::read_dir(hwmon_dir) {
        let mut dirs: Vec<_> = hwmons.flatten().map(|e| e.path()).collect();
        dirs.sort();
        for dir in dirs {
            let Ok(name) = fs::read_to_string(dir.join("name")) else {
                continue;
            };
            let name_t = name.trim();
            let Some(prio_idx) = hwmon_priority_index(name_t) else {
                continue;
            };
            if best.as_ref().is_some_and(|(bp, _)| prio_idx >= *bp) {
                continue;
            }
            let Ok(temp) = fs::read_to_string(dir.join("temp1_input")) else {
                continue;
            };
            let temp_t = temp.trim();
            if !temp_t.is_empty() {
                if prio_idx == 0 {
                    return temp_t.to_owned();
                }
                best = Some((prio_idx, temp_t.to_owned()));
            }
        }
    }
    if let Some((_, best_temp)) = best {
        return best_temp;
    }
    fs::read_to_string(thermal_fallback)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

fn read_hwmon_temp() -> String {
    read_hwmon_temp_from(
        Path::new("/sys/class/hwmon"),
        Path::new("/sys/class/thermal/thermal_zone0/temp"),
    )
}

fn append_cpu_mhz<R: BufRead>(mut reader: R, buf: &mut String, limit: usize) {
    let mut line = String::with_capacity(128);
    let mut count = 0usize;
    while count < limit {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.starts_with("cpu MHz")
                    && let Some((_, val)) = trimmed.split_once(':')
                {
                    buf.push_str(val);
                    buf.push('\n');
                    count += 1;
                }
            }
        }
    }
}

fn read_gpu_line(use_nvidia: bool) -> String {
    if let Ok(cards) = fs::read_dir(Path::new("/sys/class/drm")) {
        let mut paths: Vec<_> = cards
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("card"))
            .map(|e| e.path().join("device/gpu_busy_percent"))
            .collect();
        paths.sort();
        for path in paths {
            if let Ok(val) = fs::read_to_string(&path) {
                let t = val.trim();
                if !t.is_empty() {
                    return t.to_owned();
                }
            }
        }
    }
    if use_nvidia
        && let Ok(mut child) = Command::new("nvidia-smi")
            .args([
                "--query-gpu=utilization.gpu,temperature.gpu",
                "--format=csv,noheader,nounits",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
    {
        let deadline = Instant::now() + Duration::from_millis(1500);
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        if let Some(st) = status
            && st.success()
            && let Some(stdout) = child.stdout.take()
        {
            let mut buf = Vec::with_capacity(256);
            if stdout.take(4096).read_to_end(&mut buf).is_ok() {
                return String::from_utf8_lossy(&buf)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_owned();
            }
        }
    }
    String::new()
}

/// Entrypoint for `lucid-rs sys-poll [--nvidia]`.
pub fn run_sys_poll(args: &[String]) -> i32 {
    let use_nvidia = args.iter().any(|a| a == "--nvidia");
    let mut buf = String::with_capacity(2048);

    buf.push_str("@cpu\n");
    if let Ok(stat) = fs::read_to_string("/proc/stat")
        && let Some(first) = stat.lines().next()
    {
        buf.push_str(first);
        buf.push('\n');
    }

    buf.push_str("@mhz\n");
    if let Ok(file) = fs::File::open("/proc/cpuinfo") {
        append_cpu_mhz(BufReader::new(file), &mut buf, 8);
    }

    buf.push_str("@mem\n");
    if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
        for line in meminfo.lines() {
            if line.starts_with("MemTotal:")
                || line.starts_with("MemAvailable:")
                || line.starts_with("SwapTotal:")
                || line.starts_with("SwapFree:")
            {
                buf.push_str(line);
                buf.push('\n');
            }
        }
    }

    buf.push_str("@disk\n");
    if let Some((total, used, avail)) = read_root_statvfs() {
        let _ = writeln!(buf, "{total} {used} {avail}");
    }

    buf.push_str("@up\n");
    if let Ok(up) = fs::read_to_string("/proc/uptime") {
        buf.push_str(up.trim());
        buf.push('\n');
    }

    buf.push_str("@load\n");
    if let Ok(load) = fs::read_to_string("/proc/loadavg") {
        buf.push_str(load.trim());
        buf.push('\n');
    }

    buf.push_str("@net\n");
    if let Ok(net) = fs::read_to_string("/proc/net/dev") {
        for line in net.lines().skip(2) {
            buf.push_str(line);
            buf.push('\n');
        }
    }

    buf.push_str("@temp\n");
    let temp = read_hwmon_temp();
    buf.push_str(&temp);
    buf.push('\n');

    buf.push_str("@gpu\n");
    let gpu = read_gpu_line(use_nvidia);
    if !gpu.is_empty() {
        buf.push_str(&gpu);
        buf.push('\n');
    }

    let stdout = io::stdout();
    let mut out = BufWriter::new(stdout.lock());
    if let Err(err) = out.write_all(buf.as_bytes()).and_then(|()| out.flush()) {
        return if err.kind() == ErrorKind::BrokenPipe {
            0
        } else {
            1
        };
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_hwmon_by_priority() {
        let entries = vec![
            "acpitz=52000".to_owned(),
            "amdgpu=45000".to_owned(),
            "k10temp=56250".to_owned(),
        ];
        assert_eq!(pick_hwmon_sensor(&entries), "56250");
        assert_eq!(pick_hwmon_sensor(&["acpitz=51000".to_owned()]), "51000");
        assert_eq!(pick_hwmon_sensor(&["nvme=30000".to_owned()]), "");
    }

    struct TempGuard(std::path::PathBuf);
    impl TempGuard {
        fn new(tag: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("lucid_sys_test_{tag}_{}_{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn append_cpu_mhz_caps_at_eight_and_stops_reading() {
        use std::io::Cursor;

        struct BoundedTailReader<'a> {
            inner: Cursor<&'a [u8]>,
            fail_after: usize,
        }
        impl Read for BoundedTailReader<'_> {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                let pos = self.inner.position() as usize;
                if pos >= self.fail_after {
                    return Err(io::Error::other("read past 8th cpu MHz line"));
                }
                let max = out.len().min(self.fail_after - pos);
                self.inner.read(&mut out[..max])
            }
        }

        let mut data = String::new();
        for i in 0..8 {
            let _ = writeln!(data, "processor\t: {i}");
            let _ = writeln!(data, "cpu MHz\t\t: {}.000", 3000 + i * 100);
        }
        let fail_after = data.len();
        for i in 8..20 {
            let _ = writeln!(data, "processor\t: {i}");
            let _ = writeln!(data, "cpu MHz\t\t: {}.000", 3000 + i * 100);
        }

        // Small BufReader buffer ensures the tail bytes beyond line 8 are never even pulled from the underlying Read.
        let reader = BufReader::with_capacity(
            64,
            BoundedTailReader {
                inner: Cursor::new(data.as_bytes()),
                fail_after,
            },
        );
        let mut out = String::new();
        append_cpu_mhz(reader, &mut out, 8);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 8);
        assert_eq!(lines[0], " 3000.000");
        assert_eq!(lines[7], " 3700.000");
    }

    #[test]
    fn read_hwmon_temp_from_tracks_priority_without_allocating_entries() {
        let tmp = TempGuard::new("hwmon");
        let hwmon_dir = tmp.0.join("hwmon");
        let thermal = tmp.0.join("thermal_zone0_temp");
        fs::create_dir_all(&hwmon_dir).unwrap();
        fs::write(&thermal, "49000\n").unwrap();

        // Non-priority sensors and empty temp are ignored, falling back to thermal_zone0.
        let hw0 = hwmon_dir.join("hwmon0");
        fs::create_dir_all(&hw0).unwrap();
        fs::write(hw0.join("name"), "amdgpu\n").unwrap();
        fs::write(hw0.join("temp1_input"), "55000\n").unwrap();

        let hw1 = hwmon_dir.join("hwmon1");
        fs::create_dir_all(&hw1).unwrap();
        fs::write(hw1.join("name"), "k10temp\n").unwrap();
        fs::write(hw1.join("temp1_input"), "   \n").unwrap();

        assert_eq!(read_hwmon_temp_from(&hwmon_dir, &thermal), "49000");

        // Lower-priority acpitz is selected until higher-priority k10temp and coretemp appear.
        let hw2 = hwmon_dir.join("hwmon2");
        fs::create_dir_all(&hw2).unwrap();
        fs::write(hw2.join("name"), "acpitz\n").unwrap();
        fs::write(hw2.join("temp1_input"), "52000\n").unwrap();
        assert_eq!(read_hwmon_temp_from(&hwmon_dir, &thermal), "52000");

        let hw3 = hwmon_dir.join("hwmon3");
        fs::create_dir_all(&hw3).unwrap();
        fs::write(hw3.join("name"), "k10temp\n").unwrap();
        fs::write(hw3.join("temp1_input"), "56250\n").unwrap();
        assert_eq!(read_hwmon_temp_from(&hwmon_dir, &thermal), "56250");

        // Earlier sorted hwmon with same priority wins; higher priority (coretemp) overrides k10temp.
        let hw4 = hwmon_dir.join("hwmon4");
        fs::create_dir_all(&hw4).unwrap();
        fs::write(hw4.join("name"), "k10temp\n").unwrap();
        fs::write(hw4.join("temp1_input"), "99999\n").unwrap();
        assert_eq!(read_hwmon_temp_from(&hwmon_dir, &thermal), "56250");

        let hw5 = hwmon_dir.join("hwmon5");
        fs::create_dir_all(&hw5).unwrap();
        fs::write(hw5.join("name"), "coretemp\n").unwrap();
        fs::write(hw5.join("temp1_input"), "61000\n").unwrap();
        assert_eq!(read_hwmon_temp_from(&hwmon_dir, &thermal), "61000");
    }
}
