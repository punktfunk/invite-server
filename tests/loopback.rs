//! Runs the built server and plays a host and a device against it over loopback.

use std::io::{BufRead, BufReader, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::time::Duration;

use pf_invite::{Addrs, Message, VERSION, invite_id};

const V4: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const V6: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);
const SEALED: &[u8] = &[0x5e; 300];
const KNOCK_ID: [u8; 16] = [0xcd; 16];
/// One invite for each pairing of families: a byte its token repeats, host, then device.
const RUNS: [(u8, IpAddr, IpAddr); 3] = [(0xa1, V4, V4), (0xa2, V6, V6), (0xa3, V4, V6)];

/// The server process. Dropping it ends it, so a failed test leaves none behind.
struct Server {
    child: Child,
    stderr: BufReader<ChildStderr>,
    log: String,
    v4: SocketAddr,
    v6: SocketAddr,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start() -> Self {
        let any = [Ipv4Addr::UNSPECIFIED.into(), Ipv6Addr::UNSPECIFIED.into()];
        Self::start_with(&[], any)
    }

    /// Starts on a free port and requires the server to say it listens on `listens`.
    fn start_with(args: &[&str], listens: [IpAddr; 2]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_punktfunk-invite-server"))
            .args(["--port", "0"])
            .args(args)
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the server");
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let mut log = String::new();
        let mut listening = |listens: IpAddr, ip: IpAddr| {
            let mut line = String::new();
            stderr.read_line(&mut line).unwrap();
            log += &line;
            let addr = line.trim().strip_prefix("listening on udp ");
            let addr: SocketAddr = addr.expect(&line).parse().unwrap();
            assert_eq!(addr.ip(), listens);
            SocketAddr::new(ip, addr.port())
        };
        let (v4, v6) = (listening(listens[0], V4), listening(listens[1], V6));
        Server {
            child,
            stderr,
            log,
            v4,
            v6,
        }
    }

    /// Sends the signal and returns everything the server logged.
    fn stop(mut self, signal: &str) -> String {
        let pid = self.child.id().to_string();
        let kill = Command::new("kill").args([signal, &pid]).status().unwrap();
        assert!(kill.success());
        self.stderr.read_to_string(&mut self.log).unwrap();
        assert!(self.child.wait().unwrap().success(), "{}", self.log);
        std::mem::take(&mut self.log)
    }
}

/// A host or a device.
struct End {
    socket: UdpSocket,
    server: SocketAddr,
    addr: SocketAddr,
    cookie: [u8; 16],
}

impl End {
    /// Binds, then asks for a cookie with a Hello.
    fn new(server: &Server, ip: IpAddr) -> Self {
        let socket = UdpSocket::bind((ip, 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let addr = socket.local_addr().unwrap();
        let server = if ip.is_ipv4() { server.v4 } else { server.v6 };
        let mut end = End {
            socket,
            server,
            addr,
            cookie: [0; 16],
        };
        end.send(Message::Hello);
        end.cookie = end.receive(|message| match message {
            Message::Cookie { cookie, addr } if addr == end.addr => cookie,
            other => panic!("a cookie, not {other:?}"),
        });
        end
    }

    fn send(&self, message: Message) {
        self.send_raw(&message.encode());
    }

    fn send_raw(&self, datagram: &[u8]) {
        self.socket.send_to(datagram, self.server).unwrap();
    }

    /// The next datagram, which must come from the server's address this end sends to.
    fn receive<T>(&self, read: impl FnOnce(Message) -> T) -> T {
        let mut buffer = [0; 1024];
        let (len, from) = self.socket.recv_from(&mut buffer).expect("a reply");
        assert_eq!(from, self.server);
        read(Message::decode(&buffer[..len]).unwrap())
    }

    fn expect(&self, expected: Message) {
        self.receive(|message| assert_eq!(message, expected));
    }
}

fn exchange(server: &Server, byte: u8, host_ip: IpAddr, device_ip: IpAddr) -> [End; 2] {
    let token = [byte; 16];
    let invite_id = invite_id(&token);
    let host = End::new(server, host_ip);
    let device = End::new(server, device_ip);
    let register = Message::Register {
        cookie: host.cookie,
        invite_id,
        token,
    };
    let knock = Message::Knock {
        cookie: device.cookie,
        invite_id,
        knock_id: KNOCK_ID,
        sealed: SEALED,
    };

    host.send(register);
    host.expect(Message::Registered {
        invite_id,
        addr: host.addr,
    });

    device.send(knock);
    let mut addrs = Addrs::default();
    addrs.set(device.addr);
    host.expect(Message::KnockFwd {
        invite_id,
        knock_id: KNOCK_ID,
        addrs,
        sealed: SEALED,
    });

    host.send(Message::Answer {
        cookie: host.cookie,
        invite_id,
        token,
        knock_id: KNOCK_ID,
        sealed: SEALED,
    });
    device.expect(Message::AnswerFwd {
        knock_id: KNOCK_ID,
        sealed: SEALED,
    });

    host.send(Message::Unregister {
        cookie: host.cookie,
        invite_id,
        token,
    });
    // An Unregister has no reply. This one's reply shows the server has read it.
    host.send(Message::Hello);
    host.receive(|message| assert!(matches!(message, Message::Cookie { .. })));
    device.send(knock);
    device.expect(Message::Gone { invite_id });

    [host, device]
}

#[test]
fn a_host_and_a_device_meet_over_both_families() {
    let server = Server::start();
    for (byte, host, device) in RUNS {
        exchange(&server, byte, host, device);
    }
    let log = server.stop("-TERM");
    // Eight datagrams a run, of which the Unregister alone causes nothing.
    assert!(
        log.ends_with("totals: 24 in, 21 out, 3 dropped\nstopped\n"),
        "{log}"
    );
}

#[test]
fn the_log_holds_no_address_and_no_invite_id() {
    let server = Server::start();
    let mut ports = Vec::new();
    for (byte, host, device) in RUNS {
        let ends = exchange(&server, byte, host, device);
        ports.extend(ends.iter().map(|end| end.addr.port()));
        // Junk, an oversized datagram and another version go the server's other ways out.
        ends[0].send_raw(b"junk");
        ends[0].send_raw(&[0x10; 2000]);
        let mut older = Message::Hello.encode();
        older[5] = VERSION - 1;
        ends[0].send_raw(&older);
        ends[0].receive(|message| assert!(matches!(message, Message::Unsupported { .. })));
    }
    let log = server.stop("-INT");

    let after_start: String = log.split_inclusive('\n').skip(2).collect();
    assert_eq!(after_start, "totals: 33 in, 24 out, 9 dropped\nstopped\n");
    let log = log.to_lowercase();
    for address in ["127.0.0.1", "::1"] {
        assert!(!log.contains(address), "{log}");
    }
    for port in ports {
        assert!(!log.contains(&format!(":{port}")), "{log}");
    }
    for (byte, ..) in RUNS {
        let [a, b, ..] = invite_id(&[byte; 16]);
        for written in [
            format!("{a:02x}{b:02x}"),
            format!("{a}, {b}"),
            format!("{byte:02x}{byte:02x}"),
            format!("{byte}, {byte}"),
        ] {
            assert!(!log.contains(&written), "{log}");
        }
    }
}

#[test]
fn bind_names_the_addresses_the_server_answers_on() {
    let server = Server::start_with(&["--bind", "127.0.0.1", "--bind", "::1"], [V4, V6]);
    for (byte, host, device) in RUNS {
        exchange(&server, byte, host, device);
    }
    server.stop("-TERM");
}

#[test]
fn a_bad_argument_ends_the_start() {
    let cases: [(&[&str], &str); 7] = [
        (&["--bind"], "takes an IPv4 or IPv6 address"),
        (&["--bind", "localhost"], "takes an IPv4 or IPv6 address"),
        (
            &["--bind", "::1", "--bind", "::"],
            "twice for one address family",
        ),
        (
            &["--bind", "127.0.0.1", "--no-ipv4"],
            "--no-ipv4 turns IPv4 off",
        ),
        (&["--no-ipv6", "--bind", "::1"], "--no-ipv6 turns IPv6 off"),
        (&["--no-ipv4", "--no-ipv6"], "both address families are off"),
        (&["--port", "x"], "--port takes a number"),
    ];
    for (args, says) in cases {
        let run = Command::new(env!("CARGO_BIN_EXE_punktfunk-invite-server"))
            .args(args)
            .output()
            .unwrap();
        let log = String::from_utf8(run.stderr).unwrap();
        assert!(!run.status.success(), "{args:?}");
        assert!(log.contains(says), "{args:?}: {log}");
    }
}
