//! Connections and tasks for the media of a call: the websocket to LiveKit, with TLS
//! from ESP-IDF or without.

use std::io::{self, ErrorKind, Read, Write};
use std::mem::ManuallyDrop;
use std::net::{IpAddr, TcpStream};
use std::os::fd::FromRawFd;
use std::time::Duration;

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys::*;
use log::{error, info};
use p4m_livekit::run::{Kind, Net, Stream};

use crate::clock;
use crate::http::{attach_roots, certificate_fault, forget_faults};
use crate::tasks::{MEDIA, NORMAL, Task, unused_stack};

pub struct EspNet;

struct Connection {
    tls: *mut esp_tls_t,
    encrypted: bool,
    socket: i32,
    patience: Duration,
}
// SAFETY: it belongs to no task; whoever has it uses it alone.
unsafe impl Send for Connection {}

impl Drop for Connection {
    fn drop(&mut self) {
        unsafe { esp_tls_conn_destroy(self.tls) };
    }
}

impl Net for EspNet {
    fn connect(
        &self,
        host: &str,
        port: u16,
        tls: bool,
        timeout: Duration,
    ) -> Result<Box<dyn Stream>, String> {
        if tls {
            // Certificates have dates.
            clock::wait();
        }
        let mut config = esp_tls_cfg_t {
            timeout_ms: timeout.as_millis() as i32,
            is_plain_tcp: !tls,
            ..Default::default()
        };
        if tls {
            config.crt_bundle_attach = Some(attach_roots);
        }
        let handle = unsafe { esp_tls_init() };
        if handle.is_null() {
            return Err("no memory for a connection".into());
        }
        let mut connection = Connection {
            tls: handle,
            encrypted: tls,
            socket: -1,
            patience: timeout,
        };
        forget_faults();
        // SAFETY: the name counts with its length, not up to a zero.
        let connected = unsafe {
            let length = host.len() as i32;
            esp_tls_conn_new_sync(host.as_ptr().cast(), length, port.into(), &config, handle)
        };
        if connected != 1 {
            let fault = certificate_fault().filter(|_| tls);
            return Err(fault.unwrap_or_else(|| format!("no connection to {host}:{port}")));
        }
        let rc = unsafe { esp_tls_get_conn_sockfd(handle, &mut connection.socket) };
        EspError::convert(rc).map_err(|e| e.to_string())?;
        let _ = connection.tcp().set_nodelay(true);
        Ok(Box::new(connection))
    }

    fn spawn(&self, kind: Kind, work: Box<dyn FnOnce() + Send>) {
        let (name, stack, priority) = match kind {
            // Certificates and the handshake of DTLS need the most.
            Kind::Session => ("session", 192 * 1024, MEDIA),
            Kind::Websocket => ("websocket", 64 * 1024, NORMAL),
            Kind::Udp => ("udp", 16 * 1024, MEDIA),
        };
        let task = Task {
            name,
            stack,
            priority,
            core: Core::Core1,
        };
        let started = task.spawn(move || {
            work();
            info!(
                "task {name} is done, {} bytes of stack unused",
                unused_stack()
            );
        });
        // The call notices that nothing happens.
        if let Err(e) = started {
            error!("no task {name}: {e}");
        }
    }
}

impl Connection {
    /// The socket as the standard library sees it. ESP-IDF closes it.
    fn tcp(&self) -> ManuallyDrop<TcpStream> {
        // SAFETY: it is open for as long as `self`.
        ManuallyDrop::new(unsafe { TcpStream::from_raw_fd(self.socket) })
    }

    /// Wait until there is something to read.
    fn wait(&self) -> io::Result<()> {
        // What is already decrypted does not show at the socket.
        if self.encrypted && unsafe { esp_tls_get_bytes_avail(self.tls) } > 0 {
            return Ok(());
        }
        let mut socket = pollfd {
            fd: self.socket,
            events: POLLIN as _,
            revents: 0,
        };
        match unsafe { poll(&mut socket, 1, self.patience.as_millis() as i32) } {
            0 => Err(ErrorKind::WouldBlock.into()),
            n if n < 0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    }

    fn check(&self, done: isize) -> io::Result<usize> {
        const AGAIN: [i32; 2] = [ESP_TLS_ERR_SSL_WANT_READ, ESP_TLS_ERR_SSL_WANT_WRITE];
        match done {
            n if n >= 0 => Ok(n as usize),
            _ if !self.encrypted => Err(io::Error::last_os_error()),
            n if AGAIN.contains(&(n as i32)) => Err(ErrorKind::WouldBlock.into()),
            n => Err(io::Error::other(format!("TLS error {:#x}", -n))),
        }
    }
}

impl Read for Connection {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        self.wait()?;
        self.check(unsafe { esp_tls_conn_read(self.tls, to.as_mut_ptr().cast(), to.len()) })
    }
}

impl Write for Connection {
    fn write(&mut self, from: &[u8]) -> io::Result<usize> {
        self.check(unsafe { esp_tls_conn_write(self.tls, from.as_ptr().cast(), from.len()) })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Stream for Connection {
    fn local_ip(&self) -> io::Result<IpAddr> {
        Ok(self.tcp().local_addr()?.ip())
    }

    fn set_patience(&mut self, patience: Duration) -> io::Result<()> {
        self.patience = patience;
        Ok(())
    }
}
