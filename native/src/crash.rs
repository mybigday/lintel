//! Native crash reports (src/crash-reporter.js): minidumps of the app process, written by a
//! monitor process. A crashed process cannot write its own dump safely, so the app attaches a
//! signal or exception handler (crash-handler) that asks the monitor (minidumper) to write it.
//!
//! The monitor writes `<dir>/<time>-<pid>.dmp`, then `<dir>/<time>-<pid>.json` with the time and
//! the app's `extra` fields. It ends when the app is gone (its last client disconnects).

use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use napi::{Error, Result};
use napi_derive::napi;

/// Messages from the app to the monitor.
const MESSAGE_EXTRA: u32 = 1;

static HANDLER: OnceLock<crash_handler::CrashHandler> = OnceLock::new();

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

struct Monitor {
    dir: PathBuf,
    /// The app's process id, for the file names.
    app_pid: u32,
    /// The app's `extra` fields (JSON), last sent.
    extra: Mutex<String>,
    /// The dump being written, by its path without the extension.
    current: Mutex<Option<PathBuf>>,
}

impl minidumper::ServerHandler for Monitor {
    fn create_minidump_file(&self) -> std::io::Result<(File, PathBuf)> {
        fs::create_dir_all(&self.dir)?;
        let stem = self.dir.join(format!("{}-{}", unix_ms(), self.app_pid));
        let path = stem.with_extension("dmp");
        *self.current.lock().unwrap() = Some(stem);
        Ok((File::create(&path)?, path))
    }

    fn on_minidump_created(
        &self,
        result: std::result::Result<minidumper::MinidumpBinary, minidumper::Error>,
    ) -> minidumper::LoopAction {
        let stem = self.current.lock().unwrap().take();
        match result {
            Ok(mut dump) => {
                use std::io::Write;
                let _ = dump.file.flush();
                if let Some(stem) = stem {
                    let extra = self.extra.lock().unwrap().clone();
                    let info = format!(
                        r#"{{"type":"native","time":{},"extra":{}}}"#,
                        unix_ms(),
                        if extra.is_empty() { "{}" } else { &extra }
                    );
                    let _ = fs::write(stem.with_extension("json"), info);
                }
            }
            Err(e) => eprintln!("[lintel] the crash monitor could not write a minidump: {e}"),
        }
        // The app is gone after a crash: nothing more to watch.
        minidumper::LoopAction::Exit
    }

    fn on_message(&self, kind: u32, buffer: Vec<u8>) {
        if kind == MESSAGE_EXTRA {
            *self.extra.lock().unwrap() = String::from_utf8_lossy(&buffer).into_owned();
        }
    }

    fn on_client_disconnected(&self, clients: usize) -> minidumper::LoopAction {
        if clients == 0 {
            minidumper::LoopAction::Exit
        } else {
            minidumper::LoopAction::Continue
        }
    }
}

/// Run the crash monitor of process `app_pid` on `socket`, writing dumps into `dir`. Blocks until
/// the app is gone.
#[napi]
pub fn crash_monitor_run(socket: String, dir: String, app_pid: u32) -> Result<()> {
    let mut server = minidumper::Server::with_name(minidumper::SocketName::path(&socket))
        .map_err(|e| Error::from_reason(format!("crash monitor: {e}")))?;
    let monitor = Monitor {
        dir: PathBuf::from(dir),
        app_pid,
        extra: Mutex::new(String::new()),
        current: Mutex::new(None),
    };
    let shutdown = AtomicBool::new(false);
    server
        .run(Box::new(monitor), &shutdown, None)
        .map_err(|e| Error::from_reason(format!("crash monitor: {e}")))
}

/// Connect to the monitor on `socket` (process `monitor_pid`) and report this process's crashes
/// to it. `extra`: JSON fields that go with each report. Once per process.
#[napi]
pub fn crash_reporter_attach(socket: String, monitor_pid: u32, extra: String) -> Result<bool> {
    if HANDLER.get().is_some() {
        return Ok(false);
    }
    let client = minidumper::Client::with_name(minidumper::SocketName::path(&socket))
        .map_err(|e| Error::from_reason(format!("crash reporter: {e}")))?;
    client
        .send_message(MESSAGE_EXTRA, extra)
        .map_err(|e| Error::from_reason(format!("crash reporter: {e}")))?;
    // SAFETY: the closure runs in the crash context: it only talks to the monitor, which writes
    // the dump from its own process.
    let handler = crash_handler::CrashHandler::attach(unsafe {
        crash_handler::make_crash_event(move |context: &crash_handler::CrashContext| {
            // Messages and the dump request travel apart on macOS: a ping flushes the messages.
            let _ = client.ping();
            crash_handler::CrashEventResult::Handled(client.request_dump(context).is_ok())
        })
    })
    .map_err(|e| Error::from_reason(format!("crash reporter: {e}")))?;
    // Yama (ptrace_scope 1) lets only a parent read a process: allow the monitor.
    #[cfg(target_os = "linux")]
    handler.set_ptracer(Some(monitor_pid));
    #[cfg(not(target_os = "linux"))]
    let _ = monitor_pid;
    let _ = HANDLER.set(handler);
    Ok(true)
}

/// Crash this process on purpose (a bad memory write), to test the crash reports.
#[napi]
pub fn crash_for_test() {
    // SAFETY: not safe at all: it is the crash.
    unsafe { std::ptr::null_mut::<u8>().write_volatile(1) }
}
