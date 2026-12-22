//! Test-only counts for routed reads, by the path that answered them.
//!
//! Compiled only with the `read-path-witness` feature. A stopped read is one the
//! platform's helper process reported at the interposer's call site; its exchanges
//! are counted by packet type from that stop to the packet that lets the process
//! run again. The queued return is counted apart from both.
use std::collections::BTreeMap;
use std::sync::Mutex;

/// One process image: the session's index and its exec generation.
pub(crate) type Image = (usize, u64);

#[derive(Default)]
struct Counts {
    images: BTreeMap<Image, BTreeMap<String, u64>>,
    /// The image whose stopped read is being answered.
    stopped: Option<Image>,
}
static COUNTS: Mutex<Option<Counts>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut Counts) -> T) -> T {
    f(COUNTS.lock().unwrap().get_or_insert_default())
}
/// Add to one named count of `image`.
pub(crate) fn add(image: Image, name: &str, by: u64) {
    with(|c| {
        *c.images
            .entry(image)
            .or_default()
            .entry(name.into())
            .or_default() += by
    });
}
/// The order the run asked for, if any.
pub(crate) fn case() -> &'static str {
    static CASE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    #[cfg(not(test))]
    return CASE.get_or_init(|| std::env::var("UMBRA_READ_PATH_CASE").unwrap_or_default());
    // The library cases set it for one test at a time.
    #[cfg(test)]
    {
        let _ = &CASE;
        std::env::var("UMBRA_READ_PATH_CASE")
            .unwrap_or_default()
            .leak()
    }
}
/// True once in a run, for the case's single forced step.
pub(crate) fn once() -> bool {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    !DONE.swap(true, std::sync::atomic::Ordering::SeqCst)
}
/// One count over every image.
pub(crate) fn get(name: &str) -> u64 {
    with(|c| c.images.values().filter_map(|i| i.get(name)).sum())
}
/// The helper reported a sequential read's call site.
pub(crate) fn stopped(image: Image) {
    add(image, "stopped", 1);
    with(|c| c.stopped = Some(image));
}
/// An answered read's return was queued for the supervisor.
pub(crate) fn returned() {
    if let Some(image) = with(|c| c.stopped) {
        add(image, "returned", 1);
    }
}
/// One packet to the helper, framed.
pub(crate) fn packet(bytes: &[u8]) {
    let Some(image) = with(|c| c.stopped) else {
        return;
    };
    match bytes {
        [b'$', b'c', b'#', ..] | [b'$', b'v', b'C', ..] => with(|c| c.stopped = None),
        [b'$', kind, ..] => add(image, &format!("exchange-{}", *kind as char), 1),
        _ => {}
    }
}
/// Print one line for each image.
pub(crate) fn report() {
    let Some(counts) = COUNTS.lock().unwrap().take() else {
        return;
    };
    for ((index, exec), counts) in counts.images {
        let list: Vec<_> = counts.iter().map(|(k, v)| format!("{k}={v}")).collect();
        eprintln!("routed: reads image={index} exec={exec} {}", list.join(" "));
    }
}
