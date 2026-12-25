//! Sockets and threads of the PC, for the shell and the tests.

use std::io::{self, Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use crate::run::{Kind, Net, Stream};

struct Pc;

pub fn net() -> Arc<dyn Net> {
    Arc::new(Pc)
}

struct Tcp(TcpStream);

impl Read for Tcp {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        self.0.read(to)
    }
}

impl Write for Tcp {
    fn write(&mut self, from: &[u8]) -> io::Result<usize> {
        self.0.write(from)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl Stream for Tcp {
    fn local_ip(&self) -> io::Result<IpAddr> {
        Ok(self.0.local_addr()?.ip())
    }

    fn set_patience(&mut self, patience: Duration) -> io::Result<()> {
        self.0.set_read_timeout(Some(patience))
    }
}

impl Net for Pc {
    fn connect(
        &self,
        host: &str,
        port: u16,
        tls: bool,
        timeout: Duration,
    ) -> Result<Box<dyn Stream>, String> {
        // Certificates would need another crate, and the test server has none.
        if tls {
            return Err("only ws:// on the PC".into());
        }
        let server = (host, port).to_socket_addrs();
        let server = server.map_err(|e| e.to_string())?.next();
        let stream = TcpStream::connect_timeout(&server.ok_or("no address")?, timeout);
        let stream = stream.map_err(|e| e.to_string())?;
        let _ = stream.set_nodelay(true);
        Ok(Box::new(Tcp(stream)))
    }

    fn spawn(&self, task: Kind, work: Box<dyn FnOnce() + Send>) {
        let thread = std::thread::Builder::new().name(format!("{task:?}"));
        thread.spawn(work).expect("start a thread");
    }
}
