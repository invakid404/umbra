use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

struct SocketPath(std::path::PathBuf);

impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_dir(self.0.parent().expect("socket directory"));
    }
}

fn socket_path(_output: &Path) -> io::Result<SocketPath> {
    use std::os::unix::ffi::OsStrExt;
    let mut template = b"/tmp/umbra-clock-XXXXXX\0".to_vec();
    // mkdtemp creates a private, fresh directory and replaces only the X suffix.
    let pointer = unsafe { libc::mkdtemp(template.as_mut_ptr().cast()) };
    if pointer.is_null() {
        return Err(io::Error::last_os_error());
    }
    let directory = unsafe { std::ffi::CStr::from_ptr(pointer) };
    Ok(SocketPath(
        Path::new(std::ffi::OsStr::from_bytes(directory.to_bytes())).join("s"),
    ))
}

fn now() -> io::Result<u64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // CLOCK_MONOTONIC is shared by the two processes on this host.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64)
}

fn configure(socket: &UnixStream) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    socket.set_write_timeout(Some(Duration::from_secs(2)))
}

fn child(path: &Path) -> io::Result<()> {
    let mut socket = UnixStream::connect(path)?;
    configure(&socket)?;
    for _ in 0..64 {
        let mut byte = [0];
        socket.read_exact(&mut byte)?;
        socket.write_all(&now()?.to_le_bytes())?;
    }
    Ok(())
}

// The upper median requires a strict majority of the 64 brackets to fit.
// Scheduling outliers remain recorded; every peer must still lie in its bracket.
fn calibration(samples: &[[u64; 3]]) -> (Vec<u64>, u64, u64, bool) {
    let widths: Vec<_> = samples
        .iter()
        .map(|[before, _, after]| after.saturating_sub(*before))
        .collect();
    let mut sorted = widths.clone();
    sorted.sort_unstable();
    let bound = sorted.get(sorted.len() / 2).copied().unwrap_or(u64::MAX);
    let maximum = sorted.last().copied().unwrap_or(u64::MAX);
    let valid = samples.len() == 64
        && bound <= 50_000
        && samples
            .iter()
            .all(|[before, peer, after]| before <= peer && peer <= after);
    (widths, bound, maximum, valid)
}

fn measure(output: &Path, run: &str) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(output)?;
    let path = socket_path(output)?;
    let listener = UnixListener::bind(&path.0)?;
    listener.set_nonblocking(true)?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--child")
        .arg(&path.0)
        .stdout(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let result = (|| -> io::Result<Vec<[u64; 3]>> {
        let mut socket = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(1))
                }
                Err(error) => return Err(error),
            }
        };
        socket.set_nonblocking(false)?;
        configure(&socket)?;
        let mut samples = Vec::with_capacity(64);
        for _ in 0..64 {
            let before = now()?;
            socket.write_all(&[1])?;
            let mut bytes = [0; 8];
            socket.read_exact(&mut bytes)?;
            let after = now()?;
            samples.push([before, u64::from_le_bytes(bytes), after]);
        }
        Ok(samples)
    })();
    let end = Instant::now() + Duration::from_secs(2);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= end || result.is_err() {
            child.kill()?;
            break child.wait()?;
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    std::fs::remove_file(&path.0)?;
    let samples = result?;
    let (widths, bound, maximum, valid) = calibration(&samples);
    let value = serde_json::json!({
        "run": run, "platform": std::env::consts::OS,
        "samples": samples, "bound_ns": bound, "max_ns": maximum, "widths_ns": widths
    });
    std::fs::write(
        output.join("clock.json"),
        serde_json::to_vec_pretty(&value)?,
    )?;
    println!("clock upper median: {bound} ns; maximum: {maximum} ns");
    if !status.success() || !valid {
        return Err("clock calibration outside fixed window".into());
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [mode, path] if mode == "--child" => child(Path::new(path)).map_err(Into::into),
        [output, run] => measure(Path::new(output), run),
        _ => Err("usage: spec-trace-clock OUTPUT_DIRECTORY RUN_ID".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_scheduling_outlier_is_qualified() {
        let mut samples = [[0, 10, 20]; 64];
        samples[63] = [0, 10, 100_000];
        let (widths, bound, maximum, valid) = calibration(&samples);
        assert!(valid);
        assert_eq!(bound, 20);
        assert_eq!(maximum, 100_000);
        assert_eq!(widths[63], 100_000);
        samples[33..].fill([0, 10, 100_000]);
        assert!(calibration(&samples).3);
        samples[32] = [0, 10, 100_000];
        assert!(!calibration(&samples).3);
    }

    #[test]
    fn outside_bracket_is_refused() {
        let mut samples = [[0, 10, 20]; 64];
        samples[63] = [0, 21, 20];
        assert!(!calibration(&samples).3);
    }

    #[test]
    fn majority_wide_is_refused() {
        let mut samples = [[0, 10, 20]; 64];
        assert!(!calibration(&samples[..63]).3);
        samples[31..].fill([0, 10, 100_000]);
        assert!(!calibration(&samples).3);
    }

    #[test]
    fn declared_capture_socket_paths_fit_both_platforms() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let plan = Command::new("python3")
            .arg(root.join("spec/lib/ci.py"))
            .arg("plan")
            .arg("--root")
            .arg(root.join("spec"))
            .output()
            .unwrap();
        assert!(plan.status.success());
        let rows: Vec<serde_json::Value> = serde_json::from_slice(&plan.stdout).unwrap();
        let longest = rows
            .iter()
            .map(|row| row["artifact"].as_str().unwrap())
            .max_by_key(|name| name.len())
            .unwrap();
        let mut failures = Vec::new();
        for (root, limit) in [
            ("/hosted/macos/work/_temp", 104),
            ("/hosted/linux/work/_temp", 108),
        ] {
            let output = Path::new(root).join("protocol-traces").join(longest);
            let path = socket_path(&output).unwrap();
            if path.0.as_os_str().len() >= limit {
                failures.push((path.0.clone(), limit));
            } else {
                let directory = path.0.parent().unwrap().to_path_buf();
                let listener = UnixListener::bind(&path.0).unwrap();
                drop(listener);
                drop(path);
                assert!(!directory.exists());
            }
        }
        assert!(failures.is_empty(), "{failures:?}");
    }
}
