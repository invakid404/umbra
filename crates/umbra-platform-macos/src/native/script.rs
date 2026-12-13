//! Darwin descendant script dispatch. The caller stays stopped across the run lookup.
use super::*;
use std::process::Command;
use umbra_platform::SyscallAbi;

pub(super) struct Lookup {
    thread: ThreadId,
    regs: RegisterSet,
    path: BytePath,
    deadline: Instant,
    file: File,
}

enum File {
    Image,
    Missing,
    Denied,
    Unsupported,
    Text(Vec<u8>),
}

// Keep the read and access checks inside the existing preparation watchdog. Use
// access(2), not any-execute-bit: e.g. other-execute does not grant the owner
// execution. Never open devices or wait on a FIFO. Output fits the helper pipe.
const PROBE: &str = r#"
use Fcntl qw(O_NONBLOCK);
use filetest 'access';
my $p = shift;
unless (stat $p) { print $!{ENOENT} ? 'M' : 'U'; exit }
unless (-f _) { print 'U'; exit }
sysopen(my $f, $p, O_NONBLOCK) or do { print 'U'; exit };
my @a = stat $f;
my @b = stat $p;
die unless @a && @b && $a[0]==$b[0] && $a[1]==$b[1] && -f $f;
defined(sysread($f, my $h, 512)) or die;
if ($h =~ /^(?:\xcf\xfa\xed\xfe|\xce\xfa\xed\xfe|\xfe\xed\xfa[\xce\xcf]|\xca\xfe\xba[\xbe\xbf]|[\xbe\xbf]\xba\xfe\xca)/) {print 'I'}
elsif (!-x $p) {print 'D'}
elsif ($a[2] & 06000) {print 'U'}
else {print 'T',$h}
"#;

fn probe(
    path: &Path,
    deadline: Instant,
    ledger: &umbra_platform::shutdown::Ledger,
) -> Result<File> {
    check_time(deadline)?;
    let out = cache::command_with_ledger(
        Command::new("/usr/bin/perl")
            .args(["-T", "-e", PROBE, "--"])
            .arg(path),
        deadline,
        Some(ledger),
    )?;
    match out.stdout.as_slice() {
        b"I" => Ok(File::Image),
        b"M" => Ok(File::Missing),
        b"D" => Ok(File::Denied),
        b"U" => Ok(File::Unsupported),
        [b'T', data @ ..] if data.len() <= 512 => Ok(File::Text(data.to_vec())),
        _ => Err(error("script", "invalid header result")),
    }
}

fn check_time(deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(error("watchdog", "script preparation timed out"));
    }
    Ok(())
}

fn words(header: &[u8]) -> Option<Vec<&[u8]>> {
    let line = header.get(..header.len().min(512))?.strip_prefix(b"#!")?;
    let end = line.iter().position(|b| matches!(b, b'\n' | b'#'))?;
    let parts: Vec<_> = line[..end]
        .split(|b| matches!(b, b' ' | b'\t'))
        .filter(|part| !part.is_empty())
        .collect();
    (!parts.is_empty() && !line[..end].contains(&0)).then_some(parts)
}

// Snapshot the caller's strings, not just its pointer table. Charge both argv
// and envp, including NULs, pointers and the interpreter expansion.
fn vector(
    memory: &mut dyn TraceMemory,
    address: u64,
    budget: &mut usize,
    deadline: Instant,
) -> Result<Vec<Vec<u8>>> {
    let mut args = Vec::new();
    let mut slot = address;
    let invalid = || unsupported("malformed launch vector");
    let large = || unsupported("launch exceeds ARG_MAX");
    if slot == 0 {
        return Err(invalid());
    }
    loop {
        check_time(deadline)?;
        *budget = budget.checked_sub(8).ok_or_else(large)?;
        let next = slot.checked_add(8).ok_or_else(invalid)?;
        let mut bytes = [0; 8];
        memory.read(slot, &mut bytes)?;
        slot = next;
        let mut addr = u64::from_le_bytes(bytes);
        if addr == 0 {
            return Ok(args);
        }
        let mut value = Vec::new();
        loop {
            check_time(deadline)?;
            let mut chunk = [0; 256];
            let size = chunk.len().min(4096 - (addr as usize & 4095)).min(*budget);
            if size == 0 {
                return Err(large());
            }
            let next = addr.checked_add(size as u64).ok_or_else(invalid)?;
            memory.read(addr, &mut chunk[..size])?;
            if let Some(len) = chunk[..size].iter().position(|b| *b == 0) {
                *budget -= len + 1;
                value.extend_from_slice(&chunk[..len]);
                args.push(value);
                break;
            }
            *budget -= size;
            value.extend_from_slice(&chunk[..size]);
            addr = next;
        }
    }
}

fn expand(
    memory: &mut dyn TraceMemory,
    argv: u64,
    env: u64,
    line: &[&[u8]],
    path: &[u8],
    deadline: Instant,
) -> Result<Vec<u8>> {
    // SAFETY: sysconf reads a scalar system limit without pointer arguments.
    let mut budget = usize::try_from(unsafe { libc::sysconf(libc::_SC_ARG_MAX) })
        .map_err(|_| unsupported("ARG_MAX unavailable"))?;
    let args = vector(memory, argv, &mut budget, deadline)?;
    let first = args.first().ok_or_else(|| unsupported("empty argv"))?;
    if env != 0 {
        vector(memory, env, &mut budget, deadline)?;
    }
    budget += first.len() + 9;
    let mut data = Vec::new();
    for arg in line.iter().copied().chain([path]) {
        budget = budget
            .checked_sub(arg.len() + 9)
            .ok_or_else(|| unsupported("expanded argv exceeds ARG_MAX"))?;
        data.extend_from_slice(arg);
        data.push(0);
    }
    for arg in &args[1..] {
        data.extend_from_slice(arg);
        data.push(0);
    }
    Ok(data)
}

fn refuse(path: &BytePath, reason: &str) -> UmbraError {
    unsupported(format!(
        "cannot supervise script {}: {reason}",
        path.as_bytes().escape_ascii()
    ))
}

impl MacosTraceBackend {
    pub(super) fn lookup_script(
        &mut self,
        index: usize,
        thread: ThreadId,
        regs: &RegisterSet,
        path: &BytePath,
        deadline: Instant,
    ) -> Result<bool> {
        let name = Path::new(OsStr::from_bytes(path.as_bytes()));
        let file = probe(name, deadline, &self.ledger)?;
        if matches!(file, File::Image) {
            return Ok(false);
        }
        let s = &mut self.sessions[index];
        if s.script.is_some() {
            return Err(refuse(path, "lookup already pending"));
        }
        s.script = Some(Lookup {
            thread,
            regs: regs.clone(),
            path: path.clone(),
            deadline,
            file,
        });
        self.events.push_back(TraceEvent::ScriptLookup {
            task: s.id,
            thread,
            path: path.clone(),
        });
        Ok(true)
    }

    pub(super) fn script_reply(
        &mut self,
        index: usize,
        thread: ThreadId,
        base: bool,
    ) -> Result<()> {
        let Lookup {
            thread: owner,
            regs,
            path,
            deadline,
            file,
        } = self.sessions[index]
            .script
            .take()
            .ok_or_else(|| unsupported("unsolicited script reply"))?;
        if thread != owner {
            return Err(refuse(&path, "wrong lookup thread"));
        }
        if !base {
            return Err(refuse(&path, "modified in run"));
        }
        let answer = |s: &mut Session, mut regs: RegisterSet, code| {
            abi::DarwinArm64Abi.emulate_result(
                &mut regs,
                &EmulatedResult {
                    outcome: OperationOutcome::Failure(Errno(code)),
                    memory_writes: vec![],
                },
            )?;
            s.set_regs(thread, &regs)?;
            s.continue_run()
        };
        let source = Path::new(OsStr::from_bytes(path.as_bytes()));
        if matches!(file, File::Missing) {
            let twin = cache::launch_path(
                source,
                &self.options,
                deadline,
                Some(&self.ledger),
                self.local_development,
            )?;
            return self.start_twin(index, thread, regs, twin, None);
        }
        let line = match &file {
            File::Denied => return answer(&mut self.sessions[index], regs, libc::EACCES),
            File::Text(bytes) => words(bytes),
            _ => return Err(refuse(&path, "cannot verify executable file")),
        };
        let Some(line) = line else {
            return answer(&mut self.sessions[index], regs, libc::ENOEXEC);
        };
        let interpreter = Path::new(OsStr::from_bytes(line[0]));
        let prepare = || -> Result<Option<(PathBuf, Vec<u8>)>> {
            if !interpreter.is_absolute() {
                return Err(unsupported("relative interpreter"));
            }
            match probe(interpreter, deadline, &self.ledger)? {
                File::Text(_) => return Ok(None),
                File::Image => (),
                _ => return Err(unsupported("interpreter unavailable")),
            }
            let slot = if get(&regs, 16)? == 244 { 3 } else { 1 };
            let data = expand(
                &mut &*self.sessions[index].task,
                get(&regs, slot)?,
                get(&regs, slot + 1)?,
                &line,
                path.as_bytes(),
                deadline,
            )?;
            let twin = cache::launch_path(
                interpreter,
                &self.options,
                deadline,
                Some(&self.ledger),
                false,
            )?;
            check_time(deadline)?;
            Ok(Some((twin, data)))
        };
        let context = |mut e: UmbraError| {
            e.context = format!(
                "script {} via {}: {}",
                path.as_bytes().escape_ascii(),
                line[0].escape_ascii(),
                e.context
            );
            e
        };
        let Some((twin, data)) = prepare().map_err(context)? else {
            return answer(&mut self.sessions[index], regs, libc::ENOEXEC);
        };
        let s = &mut self.sessions[index];
        let address = s.allocate(&data).map_err(context)?;
        let mut pointers = Vec::new();
        let mut offset = 0;
        for arg in data.split_inclusive(|b| *b == 0) {
            pointers.extend_from_slice(
                &address
                    .checked_add(offset)
                    .ok_or_else(|| refuse(&path, "argv overflow"))?
                    .to_le_bytes(),
            );
            offset += arg.len() as u64;
        }
        pointers.extend_from_slice(&[0; 8]);
        let argv = s.allocate(&pointers).map_err(context)?;
        self.start_twin(index, thread, regs, twin, Some(argv))
            .map_err(context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twinsign_plan() {
        let mut line = b"#!  /usr/bin/printf\t <%s> a b  \t".to_vec();
        line.resize(511, b' ');
        line.push(b'\n');
        println!("twinsign: LF at byte 512, separate arguments, comment and CR");
        assert_eq!(
            words(&line).unwrap(),
            [b"/usr/bin/printf".as_slice(), b"<%s>", b"a", b"b"]
        );
        line.insert(511, b' ');
        assert!(words(&line).is_none());
        assert_eq!(
            words(b"#!/bin/echo x\r#tail\n").unwrap(),
            [b"/bin/echo".as_slice(), b"x\r"]
        );
        for bad in [
            b"text\n".as_slice(),
            b"#!\n",
            b"#!/bin/sh",
            b"#! /bin/\0sh\n",
        ] {
            assert!(words(bad).is_none());
        }
    }

    struct Memory(Vec<u8>);
    impl TraceMemory for Memory {
        fn read(&mut self, address: u64, out: &mut [u8]) -> Result<()> {
            let start = address as usize;
            let slice = self
                .0
                .get(start..start + out.len())
                .ok_or_else(|| unsupported("invalid address"))?;
            out.copy_from_slice(slice);
            Ok(())
        }
    }

    #[test]
    fn twinsign_registers() {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut mem = Memory(vec![0; 8192]);
        let line = [b"/bin/bash".as_slice(), b"-pu"];
        let expand_at =
            |m: &mut Memory, argv, env| expand(m, argv, env, &line, b"/my link", deadline);
        println!("twinsign: invalid, empty, >256 and oversized vectors");
        for argv in [0, 8, 8192, u64::MAX] {
            assert!(expand_at(&mut mem, argv, 0).is_err());
        }
        for slot in 1..=300 {
            mem.0[slot * 8..slot * 8 + 8].copy_from_slice(&4096u64.to_le_bytes());
        }
        mem.0[4096] = b'x';
        let saved = mem.0.clone();
        let data = expand_at(&mut mem, 8, 0).unwrap();
        assert_eq!(
            data,
            [
                b"/bin/bash\0-pu\0/my link\0".as_slice(),
                &b"x\0".repeat(299)
            ]
            .concat()
        );
        assert_eq!(mem.0, saved);
        assert!(expand_at(&mut mem, 8, u64::MAX).is_err());
        mem.0[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(expand_at(&mut mem, 8, 0).is_err());
        mem.0[8..16].copy_from_slice(&4096u64.to_le_bytes());
        mem.0[4096..].fill(1);
        assert!(expand_at(&mut mem, 8, 0).is_err());
        mem.0[8191] = 0;
        assert!(expand_at(&mut mem, 8, 0).is_err());
    }
}
