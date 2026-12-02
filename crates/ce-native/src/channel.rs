//! Authenticated local pipe transport. Writes cannot block the caller's timeout loop.
use ce_core::{Result, invalid};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::File,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, Cryptography::*, SECURITY_ATTRIBUTES},
    Storage::FileSystem::*,
    System::{IO::*, Pipes::*, Threading::*},
};
pub(crate) const MAX_FRAME: usize = 128 * 1024 * 1024;
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn event() -> Result<OwnedHandle> {
    let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if event.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(event) })
}
fn complete(
    file: &File,
    overlapped: &mut OVERLAPPED,
    timeout: Option<Duration>,
    closing: &AtomicBool,
) -> Result<usize> {
    let began = Instant::now();
    loop {
        let mut transferred = 0;
        if unsafe { GetOverlappedResult(file.as_raw_handle(), overlapped, &mut transferred, 0) }
            != 0
        {
            return Ok(transferred as usize);
        }
        if unsafe { GetLastError() } != ERROR_IO_INCOMPLETE {
            return Err(std::io::Error::last_os_error().into());
        }
        if closing.load(Ordering::Acquire) || timeout.is_some_and(|t| began.elapsed() >= t) {
            unsafe {
                CancelIoEx(file.as_raw_handle(), overlapped);
                // Completion is mandatory before the OVERLAPPED and buffer can be freed.
                GetOverlappedResult(file.as_raw_handle(), overlapped, &mut transferred, 1);
            }
            return Err(invalid("pipe I/O cancelled or timed out"));
        }
        unsafe {
            WaitForSingleObject(overlapped.hEvent, 10);
        }
    }
}
fn transfer(file: &File, bytes: &mut [u8], write: bool, closing: &AtomicBool) -> Result<usize> {
    let event = event()?;
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.hEvent = event.as_raw_handle();
    let ok = unsafe {
        if write {
            WriteFile(
                file.as_raw_handle(),
                bytes.as_ptr(),
                bytes.len() as u32,
                std::ptr::null_mut(),
                &mut overlapped,
            )
        } else {
            ReadFile(
                file.as_raw_handle(),
                bytes.as_mut_ptr(),
                bytes.len() as u32,
                std::ptr::null_mut(),
                &mut overlapped,
            )
        }
    };
    if ok == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
        return Err(std::io::Error::last_os_error().into());
    }
    complete(
        file,
        &mut overlapped,
        if write {
            None
        } else {
            Some(Duration::from_secs(5))
        },
        closing,
    )
}
pub(crate) fn nonce() -> Result<String> {
    let mut b = [0u8; 32];
    if unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            b.as_mut_ptr(),
            32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    } < 0
    {
        return Err(invalid("system random generator failed"));
    }
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}
pub(crate) struct Listener {
    file: File,
    pub name: String,
}
impl Listener {
    pub fn new(token: &str) -> Result<Self> {
        let name = format!(r"\\.\pipe\cer-{}-{token}", std::process::id());
        let mut descriptor = std::ptr::null_mut();
        let sddl = wide("D:P(A;;GA;;;SY)(A;;GA;;;OW)");
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        let attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let handle = unsafe {
            CreateNamedPipeW(
                wide(&name).as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                65536,
                65536,
                0,
                &attrs,
            )
        };
        unsafe {
            LocalFree(descriptor);
        }
        if handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self {
            file: unsafe { File::from_raw_handle(handle) },
            name,
        })
    }
    pub fn accept(self, pid: u32, timeout: Duration) -> Result<Channel> {
        let event = event()?;
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = event.as_raw_handle();
        if unsafe { ConnectNamedPipe(self.file.as_raw_handle(), &mut overlapped) } == 0 {
            match unsafe { GetLastError() } {
                ERROR_PIPE_CONNECTED => (),
                ERROR_IO_PENDING => {
                    complete(
                        &self.file,
                        &mut overlapped,
                        Some(timeout),
                        &AtomicBool::new(false),
                    )?;
                }
                code => return Err(invalid(format!("pipe connection failed: {code}"))),
            }
        }
        let mut actual = 0;
        if unsafe { GetNamedPipeClientProcessId(self.file.as_raw_handle(), &mut actual) } == 0
            || actual != pid
        {
            return Err(invalid("pipe client process identity mismatch"));
        }
        let mode = PIPE_READMODE_BYTE | PIPE_WAIT;
        if unsafe {
            SetNamedPipeHandleState(
                self.file.as_raw_handle(),
                &mode,
                std::ptr::null(),
                std::ptr::null(),
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        Channel::new(self.file, true)
    }
}
pub(crate) struct Channel {
    file: File,
    input: Vec<u8>,
    tx: Option<mpsc::Sender<Vec<u8>>>,
    writer: Option<JoinHandle<()>>,
    errors: mpsc::Receiver<String>,
    closing: Arc<AtomicBool>,
    server: bool,
}
impl Channel {
    pub fn connect(name: &str, pid: u32) -> Result<Self> {
        let start = Instant::now();
        let handle = loop {
            let h = unsafe {
                CreateFileW(
                    wide(name).as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    std::ptr::null_mut(),
                )
            };
            if h != INVALID_HANDLE_VALUE {
                break h;
            }
            if start.elapsed() > Duration::from_secs(30) {
                return Err(std::io::Error::last_os_error().into());
            }
            thread::sleep(Duration::from_millis(10));
        };
        let file = unsafe { File::from_raw_handle(handle) };
        let mut actual = 0;
        if unsafe { GetNamedPipeServerProcessId(file.as_raw_handle(), &mut actual) } == 0
            || actual != pid
        {
            return Err(invalid("pipe server process identity mismatch"));
        }
        Self::new(file, false)
    }
    fn new(file: File, server: bool) -> Result<Self> {
        let output = file.try_clone()?;
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let (etx, errors) = mpsc::channel();
        let closing = Arc::new(AtomicBool::new(false));
        let stop = closing.clone();
        let writer = thread::spawn(move || {
            while let Ok(mut bytes) = rx.recv() {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                let mut offset = 0;
                while offset < bytes.len() {
                    match transfer(&output, &mut bytes[offset..], true, &stop) {
                        Ok(0) => {
                            let _ = etx.send("zero-length pipe write".into());
                            return;
                        }
                        Ok(n) => offset += n,
                        Err(e) => {
                            let _ = etx.send(e.to_string());
                            return;
                        }
                    }
                }
            }
        });
        Ok(Self {
            file,
            input: Vec::new(),
            tx: Some(tx),
            writer: Some(writer),
            errors,
            closing,
            server,
        })
    }
    pub fn send(&self, value: &impl Serialize) -> Result<()> {
        let bytes = serde_json::to_vec(value).map_err(|e| invalid(e.to_string()))?;
        if bytes.len() > MAX_FRAME {
            return Err(invalid("protocol frame exceeds 128 MiB"));
        }
        let mut frame = Vec::with_capacity(bytes.len() + 4);
        frame.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        frame.extend(bytes);
        self.tx
            .as_ref()
            .ok_or_else(|| invalid("channel closed"))?
            .send(frame)
            .map_err(|_| invalid("pipe writer stopped"))
    }
    pub fn poll<T: DeserializeOwned>(&mut self) -> Result<Option<T>> {
        if let Ok(e) = self.errors.try_recv() {
            return Err(invalid(format!("pipe write: {e}")));
        }
        loop {
            if self.input.len() >= 4 {
                let length = u32::from_le_bytes(self.input[..4].try_into().unwrap()) as usize;
                if length > MAX_FRAME {
                    return Err(invalid("protocol frame exceeds 128 MiB"));
                }
                if self.input.len() >= length + 4 {
                    let value = serde_json::from_slice(&self.input[4..4 + length])
                        .map_err(|e| invalid(format!("invalid protocol frame: {e}")))?;
                    self.input.drain(..4 + length);
                    return Ok(Some(value));
                }
            }
            let mut available = 0;
            if unsafe {
                PeekNamedPipe(
                    self.file.as_raw_handle(),
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &mut available,
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            if available == 0 {
                return Ok(None);
            }
            let mut bytes = vec![0; (available as usize).min(65536)];
            let n = transfer(&self.file, &mut bytes, false, &self.closing)?;
            if n == 0 {
                return Err(invalid("pipe disconnected"));
            }
            self.input.extend_from_slice(&bytes[..n]);
        }
    }
}
impl Drop for Channel {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::Release);
        self.tx.take();
        unsafe {
            CancelIoEx(self.file.as_raw_handle(), std::ptr::null());
        }
        if self.server {
            unsafe {
                DisconnectNamedPipe(self.file.as_raw_handle());
            }
        }
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplex_frames_and_writer_shutdown_are_bounded() {
        let listener = Listener::new(&nonce().unwrap()).unwrap();
        let name = listener.name.clone();
        let pid = std::process::id();
        let other = thread::spawn(move || {
            let mut channel = Channel::connect(&name, pid).unwrap();
            channel.send(&"x".repeat(1024 * 1024)).unwrap();
            let start = Instant::now();
            loop {
                if let Some(value) = channel.poll::<String>().unwrap() {
                    assert_eq!(value.len(), 1024 * 1024);
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(10));
                thread::sleep(Duration::from_millis(1));
            }
            channel.send(&true).unwrap();
            let start = Instant::now();
            loop {
                if channel.poll::<bool>().unwrap() == Some(true) {
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(10));
                thread::sleep(Duration::from_millis(1));
            }
        });
        let mut channel = listener.accept(pid, Duration::from_secs(5)).unwrap();
        channel.send(&"y".repeat(1024 * 1024)).unwrap();
        let start = Instant::now();
        loop {
            if let Some(value) = channel.poll::<String>().unwrap() {
                assert_eq!(value.len(), 1024 * 1024);
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(1));
        }
        loop {
            if channel.poll::<bool>().unwrap() == Some(true) {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(1));
        }
        channel.send(&true).unwrap();
        other.join().unwrap();
        // Disconnect while a large async write is queued; dropping must cancel/join it.
        let began = Instant::now();
        let _ = channel.send(&"z".repeat(4 * 1024 * 1024));
        drop(channel);
        assert!(began.elapsed() < Duration::from_secs(5));
    }
}
