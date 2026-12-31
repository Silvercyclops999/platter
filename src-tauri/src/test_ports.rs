//! Loopback ports for tests that no other test can be handed.
//!
//! Binding port 0 and then letting the listener go frees the port, and the
//! next test to bind port 0 can be handed the same one and start answering
//! there. The ports here come from below the range the system hands out
//! for port 0 (on Linux, macOS and Windows), and each call gets a different
//! one, so nothing else in the test run ends up on them.

use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::sync::atomic::{AtomicU16, Ordering};

static NEXT_SPARE: AtomicU16 = AtomicU16::new(23_000);

/// A free loopback port. Nothing listens on it until the test binds it.
pub fn spare_port() -> u16 {
    loop {
        let port = NEXT_SPARE.fetch_add(1, Ordering::Relaxed);
        assert!(port < 32_000, "ran out of spare ports");
        if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
            return port;
        }
    }
}

/// A listener on a spare port, for a server a test may stop and expect to
/// stay silent afterwards.
pub fn spare_listener() -> TcpListener {
    loop {
        if let Ok(l) = TcpListener::bind((Ipv4Addr::LOCALHOST, spare_port())) {
            return l;
        }
    }
}

/// An address where nothing answers, until `listen` starts answering on it.
pub struct DeadPort(SocketAddr);

impl DeadPort {
    pub fn new() -> Self {
        DeadPort(dead_addr())
    }

    pub fn uri(&self) -> String {
        format!("http://{}", self.0)
    }

    /// Start answering on the same port.
    pub fn listen(self) -> TcpListener {
        TcpListener::bind(self.0).unwrap()
    }
}

/// An address that refuses every connection.
pub fn dead_addr() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, spare_port()))
}

/// `dead_addr` as an http URL.
pub fn dead_uri() -> String {
    format!("http://{}", dead_addr())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_dead_port_refuses_and_then_answers() {
        let p = DeadPort::new();
        let addr = p.0;
        assert!(tokio::net::TcpStream::connect(addr).await.is_err(), "nothing listens");
        let l = tokio::net::TcpListener::from_std({
            let l = p.listen();
            l.set_nonblocking(true).unwrap();
            l
        })
        .unwrap();
        let (c, a) = tokio::join!(tokio::net::TcpStream::connect(addr), l.accept());
        assert!(c.is_ok() && a.is_ok(), "answers once listening");
    }

    #[test]
    fn spare_ports_are_below_the_ones_port_zero_hands_out_and_never_repeat() {
        let any = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (a, b) = (spare_port(), spare_listener().local_addr().unwrap().port());
        assert_ne!(a, b);
        assert!(a < any && b < any, "{a} {b} {any}");
    }
}
