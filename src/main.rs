//! The invite server: UDP sockets and a clock around [`pf_invite::relay::Relay`].
//!
//! One thread per address family receives, hands the datagram to the relay and sends what comes
//! back on the socket of the destination's family. The main thread ticks the relay and waits for
//! SIGINT or SIGTERM. Nothing is written to disk.
//!
//! A log line never holds a sender's address or an invite id.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use pf_invite::KNOCK_LEN;
use pf_invite::relay::{Config, Relay};
use signal_hook::consts::{SIGINT, SIGTERM};
use socket2::{Domain, Socket, Type};

const PORT: u16 = 9770;
/// How often the totals and a repeating error reach the log.
const REPORT_EVERY: Duration = Duration::from_secs(600);
const USAGE: &str = "usage: punktfunk-invite-server [--port <port>] [--bind <address>]... \
                     [--no-ipv4] [--no-ipv6]\n\
                     --bind names the address to listen on, at most one per address family";

struct Server {
    relay: Mutex<Relay>,
    start: Instant,
    v4: Option<UdpSocket>,
    v6: Option<UdpSocket>,
    received: AtomicU64,
    sent: AtomicU64,
    /// Received datagrams that caused nothing to be sent. An Unregister is one of them.
    dropped: AtomicU64,
    /// Set by the first socket error of a report period. A sender can cause these at will.
    error_logged: AtomicBool,
}

struct Args {
    port: u16,
    /// The address to listen on, or `None` when the family is off.
    ipv4: Option<Ipv4Addr>,
    ipv6: Option<Ipv6Addr>,
}

fn args() -> Result<Args, String> {
    let mut port = PORT;
    let (mut bind4, mut bind6) = (None, None);
    let (mut no_ipv4, mut no_ipv6) = (false, false);
    let mut rest = std::env::args().skip(1);
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--port" => {
                let value = rest.next().and_then(|v| v.parse().ok());
                port = value.ok_or("--port takes a number from 0 to 65535")?;
            }
            "--bind" => {
                let value = rest.next().and_then(|v| v.parse().ok());
                let twice = match value.ok_or("--bind takes an IPv4 or IPv6 address")? {
                    IpAddr::V4(ip) => bind4.replace(ip).is_some(),
                    IpAddr::V6(ip) => bind6.replace(ip).is_some(),
                };
                if twice {
                    return Err("--bind is given twice for one address family".into());
                }
            }
            "--no-ipv4" => no_ipv4 = true,
            "--no-ipv6" => no_ipv6 = true,
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    if no_ipv4 && no_ipv6 {
        return Err("both address families are off".into());
    }
    if no_ipv4 && bind4.is_some() {
        return Err("--bind names an IPv4 address and --no-ipv4 turns IPv4 off".into());
    }
    if no_ipv6 && bind6.is_some() {
        return Err("--bind names an IPv6 address and --no-ipv6 turns IPv6 off".into());
    }
    Ok(Args {
        port,
        ipv4: (!no_ipv4).then(|| bind4.unwrap_or(Ipv4Addr::UNSPECIFIED)),
        ipv6: (!no_ipv6).then(|| bind6.unwrap_or(Ipv6Addr::UNSPECIFIED)),
    })
}

/// IPv6 only, so that the IPv4 socket can hold the same port.
fn bind_v6(ip: Ipv6Addr, port: u16) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV6, Type::DGRAM, None)?;
    socket.set_only_v6(true)?;
    socket.bind(&SocketAddr::from((ip, port)).into())?;
    Ok(socket.into())
}

impl Server {
    fn serve(&self, socket: &UdpSocket) {
        // One byte more than the longest message: a longer datagram arrives cut and decodes as
        // nothing.
        let mut buffer = [0; KNOCK_LEN + 1];
        let mut out = Vec::new();
        loop {
            let (len, from) = match socket.recv_from(&mut buffer) {
                Ok(received) => received,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    self.error("datagram receive", &e);
                    thread::sleep(Duration::from_millis(100));
                    continue;
                }
            };
            self.received.fetch_add(1, Relaxed);
            {
                let mut relay = self.relay.lock().expect("lock the relay");
                // Read under the lock: the relay's clock never goes back.
                relay.handle(self.start.elapsed(), from, &buffer[..len], &mut out);
            }
            let mut replied = false;
            for (to, datagram) in out.drain(..) {
                let socket = if to.is_ipv4() { &self.v4 } else { &self.v6 };
                let Some(socket) = socket else { continue };
                match socket.send_to(&datagram, to) {
                    Ok(_) => {
                        self.sent.fetch_add(1, Relaxed);
                        replied = true;
                    }
                    Err(e) => self.error("datagram send", &e),
                }
            }
            if !replied {
                self.dropped.fetch_add(1, Relaxed);
            }
        }
    }

    /// `cause` is the operating system's message, which names no address.
    fn error(&self, operation: &str, cause: &io::Error) {
        if !self.error_logged.swap(true, Relaxed) {
            eprintln!("error: {operation}: {cause}");
        }
    }

    fn totals(&self) -> [u64; 3] {
        [&self.received, &self.sent, &self.dropped].map(|n| n.load(Relaxed))
    }
}

fn report(totals: [u64; 3], last: &mut [u64; 3]) {
    if totals != *last {
        let [received, sent, dropped] = totals;
        eprintln!("totals: {received} in, {sent} out, {dropped} dropped");
        *last = totals;
    }
}

fn run() -> Result<(), String> {
    let args = args()?;
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM] {
        signal_hook::flag::register(signal, stop.clone())
            .map_err(|e| format!("register signal handler: {e}"))?;
    }

    let mut secret = [0; 32];
    getrandom::fill(&mut secret).map_err(|e| format!("read random secret: {e}"))?;

    let v4 = args.ipv4.map(|ip| UdpSocket::bind((ip, args.port)));
    let v4 = v4.transpose();
    let v4 = v4.map_err(|e| format!("bind IPv4 port {}: {e}", args.port))?;
    let v6 = args.ipv6.map(|ip| bind_v6(ip, args.port)).transpose();
    let v6 = v6.map_err(|e| format!("bind IPv6 port {}: {e}", args.port))?;

    let server = Arc::new(Server {
        relay: Mutex::new(Relay::new(Config::default(), secret)),
        start: Instant::now(),
        v4,
        v6,
        received: AtomicU64::new(0),
        sent: AtomicU64::new(0),
        dropped: AtomicU64::new(0),
        error_logged: AtomicBool::new(false),
    });
    for ipv4 in [true, false] {
        let socket = if ipv4 { &server.v4 } else { &server.v6 };
        let Some(socket) = socket else { continue };
        let local = socket
            .local_addr()
            .map_err(|e| format!("read listening address: {e}"))?;
        let server = server.clone();
        thread::Builder::new()
            .spawn(move || {
                let socket = if ipv4 { &server.v4 } else { &server.v6 };
                server.serve(socket.as_ref().expect("this family is bound"));
            })
            .map_err(|e| format!("start socket thread: {e}"))?;
        eprintln!("listening on udp {local}");
    }

    let mut last = [0; 3];
    let mut ticked = Instant::now();
    let mut reported = Instant::now();
    while !stop.load(Relaxed) {
        thread::sleep(Duration::from_millis(200));
        if ticked.elapsed() >= Duration::from_secs(1) {
            let mut relay = server.relay.lock().expect("lock the relay");
            relay.tick(server.start.elapsed());
            ticked = Instant::now();
        }
        if reported.elapsed() >= REPORT_EVERY {
            report(server.totals(), &mut last);
            server.error_logged.store(false, Relaxed);
            reported = Instant::now();
        }
    }
    report(server.totals(), &mut last);
    eprintln!("stopped");
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
