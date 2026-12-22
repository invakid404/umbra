//! Shared pages that carry routed sequential reads without stopping a program.
//!
//! Each freshly armed image has one slot page, mapped into it and into this
//! process. A reader claims a slot, writes its request, publishes it and sleeps on
//! the slot's own word. The platform accepts the request on its event thread, gives
//! it to the supervisor as an ordinary call entry, writes the bytes through the task
//! port and answers in the slot. A read the page cannot take uses the stop path.
//!
//! Every image also maps one bell page. A reader changes the bell's word after it
//! publishes, and one service thread turns that into a byte on a pipe the event
//! thread polls beside its helper connections. The thread only does that: it never
//! looks at a request.
//!
//! **Where two sides can change a slot's word, both use compare-and-swap**, so each
//! request is answered or retired once. The reader alone frees its finished slot, by
//! a store. Closing sets the page's state first, then goes slot by slot: it changes
//! the word of one not yet accepted before it wakes that reader. A reader checks the
//! state after it claims, so a late one sees the close or is seen by it.
//!
//! The layout is a wire format, mirrored by `umbra_interpose.c`.
use crate::error;
use mach2::traps::mach_task_self;
use std::cell::Cell;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex, Weak};
use umbra_core::Result;

extern "C" {
    fn __ulock_wait(operation: u32, address: *mut u32, value: u64, timeout: u32) -> i32;
    fn __ulock_wake(operation: u32, address: *mut u32, value: u64) -> i32;
}
/// `UL_COMPARE_AND_WAIT_SHARED`: the word may be mapped in several processes.
const SHARED: u32 = 3;

const PAGE: u64 = 16384;
/// Requests one image can have waiting. A further reader uses the stop path.
const SLOTS: u32 = 64;

// Words of the slot page's header.
const STATE: u64 = 0;
const GATE: u64 = 4;
const COUNT: u64 = 8;
#[cfg(feature = "read-path-witness")]
const BUSY: u64 = 16;
#[cfg(feature = "read-path-witness")]
const GATED: u64 = 20;
const OPEN: u32 = 1;
const CLOSED: u32 = 2;

// A slot: its word, then thread, descriptor, buffer, length, value and failure.
const FIRST: u64 = 64;
const STRIDE: u64 = 64;
const REQUEST: u64 = 8;
const VALUE: u64 = 40;
const FAILED: u64 = 48;
const CLAIMED: u32 = 1;
const PUBLISHED: u32 = 2;
const ACCEPTED: u32 = 3;
const ANSWERED: u32 = 4;
const RETIRED: u32 = 5;

/// Fail a setup step when a test asks for it. The steps are numbered in order.
fn step(_number: u32) -> Result<()> {
    #[cfg(feature = "read-path-witness")]
    if crate::read_witness::case() == format!("setup-{_number}")
        || (_number == 8 && crate::read_witness::case() == "setup-9")
    {
        crate::read_witness::add((0, 0), "setup-failed", 1);
        return Err(error("read channel", format!("test: step {_number}")));
    }
    Ok(())
}
fn mach(code: i32, operation: &str) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(error(operation, format!("Mach status {code}")))
    }
}
fn system(result: i32, operation: &str) -> Result<i32> {
    if result == -1 {
        Err(error(operation, std::io::Error::last_os_error()))
    } else {
        Ok(result)
    }
}
/// Remove a page this process mapped into a program.
fn unmap(task: u32, address: u64) {
    // SAFETY: the address came from `Page::share` on this task.
    unsafe { mach2::vm::mach_vm_deallocate(task, address, PAGE) };
}

/// One page of this process, released on drop.
struct Page(u64);
impl Page {
    fn new() -> Result<Self> {
        let mut address = 0;
        // SAFETY: a new anonymous mapping in this process.
        let result =
            unsafe { mach2::vm::mach_vm_allocate(mach_task_self(), &mut address, PAGE, 1) };
        mach(result, "read channel page").map(|()| Self(address))
    }
    /// Map this page into `task`. A child the task forks does not get it.
    fn share(&self, task: u32) -> Result<u64> {
        let (mut address, mut current, mut maximum) = (0, 0, 0);
        // SAFETY: valid out pointers; the source is this whole live page.
        let result = unsafe {
            mach2::vm::mach_vm_remap(
                task,
                &mut address,
                PAGE,
                0,
                mach2::vm_statistics::VM_FLAGS_ANYWHERE,
                mach_task_self(),
                self.0,
                0,
                &mut current,
                &mut maximum,
                mach2::vm_inherit::VM_INHERIT_NONE,
            )
        };
        mach(result, "read channel map").map(|()| address)
    }
    fn word(&self, offset: u64) -> &AtomicU32 {
        debug_assert!(offset + 4 <= PAGE && offset.is_multiple_of(4));
        // SAFETY: an aligned word of the live page; every side uses atomics.
        unsafe { &*((self.0 + offset) as *const AtomicU32) }
    }
    fn wake(&self, offset: u64) {
        // SAFETY: an aligned word of the live page. No sleeper is not an error.
        unsafe { __ulock_wake(SHARED, self.word(offset).as_ptr(), 0) };
    }
}
impl Drop for Page {
    fn drop(&mut self) {
        unmap(unsafe { mach_task_self() }, self.0);
    }
}

struct Bell {
    page: Page,
    writer: OwnedFd,
    stop: AtomicBool,
}
impl Bell {
    fn ring(&self) {
        // SAFETY: one readable byte. A full pipe is already readable.
        unsafe { libc::write(self.writer.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
    }
    fn serve(&self) {
        let mut seen = 0;
        while !self.stop.load(SeqCst) {
            let word = self.page.word(0);
            let now = word.load(SeqCst);
            if now != seen {
                seen = now;
                self.ring();
            } else {
                // SAFETY: an aligned word of a page this thread keeps alive.
                unsafe { __ulock_wait(SHARED, word.as_ptr(), u64::from(seen), 0) };
            }
        }
    }
}

/// The bell and its thread, one for a run. Dropping it joins the thread.
pub(crate) struct Service {
    bell: Arc<Bell>,
    reader: OwnedFd,
    /// A request was left waiting when the pipe was last emptied.
    held: AtomicBool,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Service {
    pub(crate) fn new() -> Result<Self> {
        step(0)?;
        let page = Page::new()?;
        step(1)?;
        let mut fds = [0; 2];
        // SAFETY: a valid array for the two new descriptors, owned at once.
        let [reader, writer] = unsafe {
            system(libc::pipe(fds.as_mut_ptr()), "read channel pipe")?;
            fds.map(|fd| OwnedFd::from_raw_fd(fd))
        };
        for (number, command, value) in [
            (2, libc::F_SETFD, libc::FD_CLOEXEC),
            (3, libc::F_SETFL, libc::O_NONBLOCK),
        ] {
            step(number)?;
            for fd in [&reader, &writer] {
                // SAFETY: an integer command on an owned descriptor.
                let result = unsafe { libc::fcntl(fd.as_raw_fd(), command, value) };
                system(result, "read channel pipe")?;
            }
        }
        let bell = Arc::new(Bell {
            page,
            writer,
            stop: AtomicBool::new(false),
        });
        step(4)?;
        let served = bell.clone();
        let thread = std::thread::Builder::new()
            .name("read-channel".into())
            .spawn(move || served.serve())
            .map_err(|e| error("read channel thread", e))?;
        Ok(Self {
            bell,
            reader,
            held: AtomicBool::new(false),
            thread: Some(thread),
        })
    }
    /// Readable once a reader has published.
    pub(crate) fn fd(&self) -> i32 {
        self.reader.as_raw_fd()
    }
    pub(crate) fn drain(&self) {
        let mut bytes = [0u8; 256];
        // SAFETY: a writable buffer; the descriptor does not block.
        while unsafe { libc::read(self.fd(), bytes.as_mut_ptr().cast(), 256) } == 256 {}
    }
    /// A request waits that cannot be accepted now.
    pub(crate) fn hold(&self) {
        self.held.store(true, SeqCst);
    }
    /// What held a request may have ended: have the event thread look again.
    pub(crate) fn rescan(&self) {
        if self.held.swap(false, SeqCst) {
            self.bell.ring();
        }
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        self.bell.stop.store(true, SeqCst);
        self.bell.page.word(0).fetch_add(1, SeqCst);
        self.bell.page.wake(0);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The run's service, if any image has a page. The pages keep it: it goes with the
/// last one, and at once when a setup fails that no other page needs it for.
#[derive(Clone, Default)]
pub(crate) struct SharedService(Arc<Mutex<Weak<Service>>>);
impl SharedService {
    pub(crate) fn current(&self) -> Option<Arc<Service>> {
        self.0.lock().unwrap().upgrade()
    }
    fn obtain(&self) -> Result<Arc<Service>> {
        let mut kept = self.0.lock().unwrap();
        if let Some(service) = kept.upgrade() {
            return Ok(service);
        }
        let service = Arc::new(Service::new()?);
        *kept = Arc::downgrade(&service);
        Ok(service)
    }
}

/// One image's slot page.
pub(crate) struct Channel {
    page: Page,
    _service: Arc<Service>,
    next: Cell<u32>,
    /// Where the image has the slot page and the bell page.
    pub(crate) slots: u64,
    pub(crate) bell: u64,
}
impl Channel {
    /// Map both pages into `task`. A failure leaves nothing behind.
    pub(crate) fn open(task: u32, run: &SharedService) -> Result<Self> {
        let service = run.obtain()?;
        step(5)?;
        let page = Page::new()?;
        page.word(COUNT).store(SLOTS, SeqCst);
        page.word(STATE).store(OPEN, SeqCst);
        step(6)?;
        let slots = page.share(task)?;
        let bell = step(7)
            .and_then(|()| service.bell.page.share(task))
            .inspect_err(|_| unmap(task, slots))?;
        Ok(Self {
            page,
            _service: service,
            next: Cell::new(0),
            slots,
            bell,
        })
    }
    /// The last setup step, between the two writes that name the pages.
    pub(crate) fn publish_step() -> Result<()> {
        step(8)
    }
    /// A test can also fail the write that clears the names after step 8.
    pub(crate) fn clear_step() -> Result<()> {
        step(9)
    }
    /// Undo `open` for an image that does not run with it.
    pub(crate) fn withdraw(self, task: u32) {
        unmap(task, self.slots);
        unmap(task, self.bell);
    }
    fn slot(&self, slot: u32) -> u64 {
        FIRST + STRIDE * u64::from(slot)
    }
    /// Whether a reader may publish. A read inside a return window must not wait
    /// for the window it holds open, so it uses the stop path.
    pub(crate) fn gate(&self, open: bool) {
        self.page.word(GATE).store(u32::from(open), SeqCst);
    }
    /// Published requests that are not accepted.
    pub(crate) fn waiting(&self) -> usize {
        (0..SLOTS)
            .filter(|&slot| self.page.word(self.slot(slot)).load(SeqCst) == PUBLISHED)
            .count()
    }
    /// Accept the next request: its slot, then thread, descriptor, buffer, length.
    pub(crate) fn take(&self) -> Option<(u32, [u64; 4])> {
        if self.page.word(STATE).load(SeqCst) != OPEN {
            return None;
        }
        let slot = (0..SLOTS)
            .map(|k| (self.next.get() + k) % SLOTS)
            .find(|&slot| self.change(slot, PUBLISHED, ACCEPTED))?;
        self.next.set((slot + 1) % SLOTS);
        // SAFETY: four words of an accepted slot, which its reader leaves alone.
        // Read once each: the program can still write to its own page.
        let request = [0, 1, 2, 3].map(|i| unsafe {
            ((self.page.0 + self.slot(slot) + REQUEST + 8 * i) as *const u64).read_volatile()
        });
        Some((slot, request))
    }
    fn change(&self, slot: u32, from: u32, to: u32) -> bool {
        let word = self.page.word(self.slot(slot));
        let changed = word.compare_exchange(from, to, SeqCst, SeqCst).is_ok();
        #[cfg(feature = "read-path-witness")]
        if changed {
            crate::read_witness::add((0, 0), &format!("slot-{from}-{to}"), 1);
        }
        changed
    }
    fn finish(&self, slot: u32, from: u32, to: u32) {
        if self.change(slot, from, to) {
            self.page.wake(self.slot(slot));
        }
    }
    /// Answer an accepted request.
    pub(crate) fn answer(&self, slot: u32, value: u64, failed: bool) {
        let base = self.page.0 + self.slot(slot);
        // SAFETY: two words of an accepted slot. The word's change orders them.
        unsafe {
            ((base + VALUE) as *mut u64).write_volatile(value);
            ((base + FAILED) as *mut u64).write_volatile(u64::from(failed));
        }
        self.finish(slot, ACCEPTED, ANSWERED);
    }
    /// Send an accepted request, which has had no effect, to the stop path.
    pub(crate) fn retire(&self, slot: u32) {
        self.finish(slot, ACCEPTED, RETIRED);
    }
    /// Send every waiting request to the stop path. None is accepted on the way.
    pub(crate) fn release(&self) {
        for slot in 0..SLOTS {
            self.finish(slot, PUBLISHED, RETIRED);
        }
    }
    /// Stop taking requests. Accepted ones are still answered.
    pub(crate) fn close(&self) {
        self.page.word(STATE).store(CLOSED, SeqCst);
        for slot in 0..SLOTS {
            self.finish(slot, CLAIMED, RETIRED);
            self.finish(slot, PUBLISHED, RETIRED);
        }
    }
    /// The reads that found every slot taken, and those that met the gate, since
    /// the last call.
    #[cfg(feature = "read-path-witness")]
    pub(crate) fn fallbacks(&self) -> [(&'static str, u64); 2] {
        [("busy", BUSY), ("gated", GATED)]
            .map(|(name, word)| (name, u64::from(self.page.word(word).swap(0, SeqCst))))
    }
}
impl Drop for Channel {
    fn drop(&mut self) {
        self.close();
    }
}
