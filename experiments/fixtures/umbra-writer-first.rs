use std::{fs::OpenOptions, io::Write, os::fd::AsRawFd};
fn main() {
    let args: Vec<_> = std::env::args().collect();
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&args[4])
        .unwrap();
    let result = file.try_lock();
    eprintln!(
        "routed: mark=first fd={} result={result:?}",
        file.as_raw_fd()
    );
    result.unwrap();
    file.write_all(args[3].as_bytes()).unwrap();
    file.unlock().unwrap();
    file.try_lock().unwrap();
}
