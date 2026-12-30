//! Addresses on this machine that refuse every connection, for tests.
//!
//! Binding port 0 and then dropping the listener frees the port, and the
//! next test to bind port 0 can be handed the same one and start answering
//! there. A port held here stays bound with nothing listening, so connects
//! are refused and no other test can take it.

use std::net::SocketAddr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU16, Ordering};
use tokio::net::TcpSocket;

/// A local port that is bound but not listening. It refuses connections
/// for as long as this value lives, and `listen` starts answering on it.
pub struct DeadPort {
    socket: TcpSocket,
    addr: SocketAddr,
}

impl DeadPort {
    pub fn new() -> Self {
        let socket = TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = socket.local_addr().unwrap();
        DeadPort { socket, addr }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn uri(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Start answering on the same port.
    pub fn listen(self) -> std::net::TcpListener {
        self.socket.listen(1024).unwrap().into_std().unwrap()
    }
}

static HELD: Mutex<Vec<TcpSocket>> = Mutex::new(Vec::new());

/// A refusing address that stays that way until the test run ends.
pub fn dead_addr() -> SocketAddr {
    let p = DeadPort::new();
    let addr = p.addr;
    HELD.lock().unwrap().push(p.socket);
    addr
}

/// `dead_addr` as an http URL.
pub fn dead_uri() -> String {
    format!("http://{}", dead_addr())
}

/// Ports below the range the system hands out for port 0, on Linux, macOS
/// and Windows, so a test binding port 0 never lands on one of these.
static NEXT_SPARE: AtomicU16 = AtomicU16::new(23_000);

/// A free loopback port for code under test to bind itself. Each call gets
/// a different one, so no two tests share it.
pub fn spare_port() -> u16 {
    loop {
        let port = NEXT_SPARE.fetch_add(1, Ordering::Relaxed);
        assert!(port < 32_000, "ran out of spare ports");
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_held_port_refuses_and_then_answers() {
        let p = DeadPort::new();
        let addr = p.addr();
        assert!(tokio::net::TcpStream::connect(addr).await.is_err(), "nothing listens");
        let l = tokio::net::TcpListener::from_std(p.listen()).unwrap();
        let (c, a) = tokio::join!(tokio::net::TcpStream::connect(addr), l.accept());
        assert!(c.is_ok() && a.is_ok(), "answers once listening");
        let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        assert_ne!(other.local_addr().unwrap(), dead_addr());
    }

    #[test]
    fn spare_ports_are_never_handed_out_twice() {
        let (a, b) = (spare_port(), spare_port());
        assert_ne!(a, b);
        assert!(std::net::TcpListener::bind(("127.0.0.1", a)).is_ok());
    }
}
