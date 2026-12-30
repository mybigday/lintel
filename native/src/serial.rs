//! Serial ports (`NativeSerial`, §6),
//! on the `serialport` crate: Windows, macOS and Linux. On Linux the ports come from sysfs (no
//! libudev), with the USB vendor and product IDs.
//!
//! Each open port has a reader thread: it reads with a short timeout, so a close stops it, and
//! sends what it reads to JS. A read error (the device was unplugged) goes to JS once and ends
//! the thread. Writes run on libuv's pool: a write at a low baud rate can take a while.

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use napi::bindgen_prelude::{AsyncTask, Buffer, Unknown};
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi::{Error, Result, Task};
use napi_derive::napi;
use serialport::{DataBits, Parity, SerialPort, SerialPortType, StopBits};

/// Gets what the port read. Not weak: an open port keeps the app thread's loop alive.
pub type DataFn = ThreadsafeFunction<Buffer, Unknown<'static>, Buffer, napi::Status, false>;
/// Gets why reading stopped (the port is gone).
pub type ErrorFn = ThreadsafeFunction<String, Unknown<'static>, String, napi::Status, false>;

struct Open {
    writer: Arc<Mutex<Box<dyn SerialPort>>>,
    stop: Arc<AtomicBool>,
    reader: std::thread::JoinHandle<()>,
}

fn ports() -> &'static Mutex<HashMap<u32, Open>> {
    static PORTS: OnceLock<Mutex<HashMap<u32, Open>>> = OnceLock::new();
    PORTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn reason(e: impl std::fmt::Display) -> Error {
    Error::from_reason(e.to_string())
}

#[napi(object)]
pub struct SerialPortInfo {
    /// What `serial_open` takes: /dev/ttyUSB0, COM3...
    pub name: String,
    pub vendor_id: Option<u32>,
    pub product_id: Option<u32>,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub serial_number: Option<String>,
}

/// A built-in UART slot (ttyS*) that the kernel lists with no UART behind it: its sysfs `type`
/// is 0 (PORT_UNKNOWN). Most PCs list 32 of them.
#[cfg(target_os = "linux")]
fn no_uart(name: &str) -> bool {
    let Some(tty) = name.strip_prefix("/dev/").filter(|t| t.starts_with("ttyS")) else {
        return false;
    };
    std::fs::read_to_string(format!("/sys/class/tty/{tty}/type")).is_ok_and(|t| t.trim() == "0")
}

/// Sort key: the name with its last number as a number (ttyS2 before ttyS10, COM2 before COM10).
fn sort_key(name: &str) -> (String, u64) {
    let digits = name.len() - name.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let (head, tail) = name.split_at(name.len() - digits);
    (head.to_string(), tail.parse().unwrap_or(0))
}

/// The serial ports, sorted by name (the generator's `fd` path may be an index in this list).
#[napi]
pub fn serial_list() -> Result<Vec<SerialPortInfo>> {
    // The crate's Linux scan panics without this folder (some containers).
    #[cfg(target_os = "linux")]
    if !std::path::Path::new("/sys/class/tty").is_dir() {
        return Ok(Vec::new());
    }
    let mut list = serialport::available_ports().map_err(reason)?;
    #[cfg(target_os = "linux")]
    list.retain(|p| !no_uart(&p.port_name));
    list.sort_by_cached_key(|p| sort_key(&p.port_name));
    Ok(list
        .into_iter()
        .map(|p| {
            let usb = match p.port_type {
                SerialPortType::UsbPort(u) => Some(u),
                _ => None,
            };
            SerialPortInfo {
                name: p.port_name,
                vendor_id: usb.as_ref().map(|u| u.vid.into()),
                product_id: usb.as_ref().map(|u| u.pid.into()),
                manufacturer: usb.as_ref().and_then(|u| u.manufacturer.clone()),
                product: usb.as_ref().and_then(|u| u.product.clone()),
                serial_number: usb.and_then(|u| u.serial_number),
            }
        })
        .collect())
}

/// The Web Serial options the generator gives.
#[napi(object)]
pub struct SerialOptions {
    pub baud_rate: u32,
    /// 5 to 8; default 8.
    pub data_bits: Option<u32>,
    /// 1 or 2; default 1.
    pub stop_bits: Option<u32>,
    /// "none" (default), "odd" or "even".
    pub parity: Option<String>,
}

/// Open the port `name`; `on_data` gets what it reads, `on_error` why reading stopped.
/// Gives the id for `serial_write` and `serial_close`.
#[napi]
pub fn serial_open(
    name: String,
    options: SerialOptions,
    on_data: DataFn,
    on_error: ErrorFn,
) -> Result<u32> {
    let data_bits = match options.data_bits.unwrap_or(8) {
        5 => DataBits::Five,
        6 => DataBits::Six,
        7 => DataBits::Seven,
        8 => DataBits::Eight,
        n => return Err(reason(format!("{n} data bits: 5 to 8 only"))),
    };
    let stop_bits = match options.stop_bits.unwrap_or(1) {
        1 => StopBits::One,
        2 => StopBits::Two,
        n => return Err(reason(format!("{n} stop bits: 1 or 2 only"))),
    };
    let parity = match options.parity.as_deref().unwrap_or("none") {
        "none" => Parity::None,
        "odd" => Parity::Odd,
        "even" => Parity::Even,
        p => return Err(reason(format!("parity {p}: none, odd or even only"))),
    };
    let port = serialport::new(&name, options.baud_rate)
        .data_bits(data_bits)
        .stop_bits(stop_bits)
        .parity(parity)
        .timeout(Duration::from_millis(100))
        .open()
        .map_err(|e| reason(format!("{name}: {e}")))?;
    let mut reader = port.try_clone().map_err(reason)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let reader = std::thread::Builder::new()
        .name("lintel-serial".into())
        .spawn(move || {
            let mut buf = [0u8; 4096];
            while !stopped.load(Ordering::Relaxed) {
                match reader.read(&mut buf) {
                    Ok(0) => {}
                    Ok(n) => {
                        on_data.call(
                            buf[..n].to_vec().into(),
                            ThreadsafeFunctionCallMode::NonBlocking,
                        );
                    }
                    Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                    Err(e) => {
                        if !stopped.load(Ordering::Relaxed) {
                            on_error.call(e.to_string(), ThreadsafeFunctionCallMode::NonBlocking);
                        }
                        break;
                    }
                }
            }
        })
        .map_err(reason)?;
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    ports().lock().unwrap().insert(
        id,
        Open {
            writer: Arc::new(Mutex::new(port)),
            stop,
            reader,
        },
    );
    Ok(id)
}

pub struct SerialWriteTask {
    writer: Arc<Mutex<Box<dyn SerialPort>>>,
    data: Vec<u8>,
}

impl Task for SerialWriteTask {
    type Output = ();
    type JsValue = ();

    fn compute(&mut self) -> Result<()> {
        let mut port = self.writer.lock().unwrap();
        // The port's timeout is the reader's; a write may take longer at a low baud rate.
        let _ = port.set_timeout(Duration::from_secs(10));
        port.write_all(&self.data).map_err(reason)?;
        port.flush().map_err(reason)
    }

    fn resolve(&mut self, _env: napi::Env, _output: ()) -> Result<()> {
        Ok(())
    }
}

/// Write `data`; resolves when it went out. Writes can run at the same time on the pool, so the
/// caller waits for one before the next (util.desktop.js queues them).
#[napi]
pub fn serial_write(id: u32, data: Buffer) -> Result<AsyncTask<SerialWriteTask>> {
    let writer = ports()
        .lock()
        .unwrap()
        .get(&id)
        .map(|o| o.writer.clone())
        .ok_or_else(|| reason(format!("serial port {id} is not open")))?;
    Ok(AsyncTask::new(SerialWriteTask {
        writer,
        data: data.to_vec(),
    }))
}

pub struct SerialCloseTask {
    open: Option<Open>,
}

impl Task for SerialCloseTask {
    type Output = ();
    type JsValue = ();

    fn compute(&mut self) -> Result<()> {
        if let Some(open) = self.open.take() {
            open.stop.store(true, Ordering::Relaxed);
            // The reader's handle is a second handle to the device: the port is free (it is
            // opened for this process only) when both are closed.
            let _ = open.reader.join();
        }
        Ok(())
    }

    fn resolve(&mut self, _env: napi::Env, _output: ()) -> Result<()> {
        Ok(())
    }
}

/// Close the port; resolves when the device is free again (within the reader's timeout).
#[napi]
pub fn serial_close(id: u32) -> AsyncTask<SerialCloseTask> {
    AsyncTask::new(SerialCloseTask {
        open: ports().lock().unwrap().remove(&id),
    })
}
