use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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

fn measure(output: &Path, run: &str) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(output)?;
    let path = output.join("clock.sock");
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--child")
        .arg(&path)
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
    std::fs::remove_file(path)?;
    let samples = result?;
    let bound = samples
        .iter()
        .map(|[before, _, after]| after - before)
        .max()
        .unwrap();
    let value = serde_json::json!({
        "run": run, "platform": std::env::consts::OS,
        "samples": samples, "bound_ns": bound
    });
    std::fs::write(
        output.join("clock.json"),
        serde_json::to_vec_pretty(&value)?,
    )?;
    println!("clock bracket bound: {bound} ns");
    if !status.success()
        || bound > 50_000
        || samples
            .iter()
            .any(|[before, peer, after]| !(before <= peer && peer <= after))
    {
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
