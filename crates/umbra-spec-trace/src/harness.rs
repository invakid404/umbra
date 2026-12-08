//! Explicitly invoked by a test before it creates routed connections.
use std::fs::File;
use std::io;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::thread::JoinHandle;
use std::time::Duration;

pub struct Capture {
    reader: Option<JoinHandle<io::Result<u64>>>,
    output: PathBuf,
}

impl Capture {
    pub fn start(test: &str) -> Self {
        let output = PathBuf::from(
            std::env::var_os("UMBRA_SPEC_TRACE_OUTPUT")
                .expect("traced test requires UMBRA_SPEC_TRACE_OUTPUT"),
        );
        let run = std::env::var("UMBRA_SPEC_TRACE_RUN")
            .expect("traced test requires UMBRA_SPEC_TRACE_RUN");
        std::fs::create_dir_all(&output).expect("create harness trace directory");
        let mut file = File::create(output.join("events.ndjson")).expect("open harness trace");
        let (writer, mut reader) = UnixStream::pair().expect("open harness trace socket");
        reader
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("bound trace reader");
        let recorder = crate::recorder::Recorder::from_harness(writer, run, "harness".into())
            .expect("configure harness trace");
        crate::install(recorder).expect("install trace before operations");
        let reader = std::thread::spawn(move || io::copy(&mut reader, &mut file));
        crate::record(
            "trace.Start",
            crate::json!({
                "test": test, "peers": ["ABIClient", "ControlClient", "PlatformServerThread"],
                "connections": ["platform-1"]
            }),
        );
        Self {
            reader: Some(reader),
            output,
        }
    }

    pub fn finish(mut self) {
        crate::process().expect("installed recorder").finish();
        let failures = crate::capture_failures();
        self.collect();
        assert_eq!(failures, 0, "trace capture failed");
    }

    fn collect(&mut self) {
        if let Some(reader) = self.reader.take() {
            let result = reader.join();
            let read_failed = !matches!(&result, Ok(Ok(_)));
            let failures = crate::capture_failures() + u64::from(read_failed);
            eprintln!("spec-trace write_failures={failures}");
            std::fs::write(
                self.output.join("capture.json"),
                crate::json!({"failures": failures, "reader_ok": !read_failed}).to_string(),
            )
            .expect("write capture status");
            if !std::thread::panicking() {
                assert!(!read_failed, "trace reader failed: {result:?}");
            }
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if self.reader.is_some() {
            if let Some(recorder) = crate::process() {
                recorder.close();
            }
            self.collect();
        }
    }
}
