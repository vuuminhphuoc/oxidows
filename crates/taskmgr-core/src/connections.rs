//! Which program holds which port: the TCP connections, the ports programs listen on and the open
//! UDP ports, read from Windows' tables, and the search of the Connections page.
//!
//! The tables come as 32-bit words exactly as Windows wrote them, so everything that takes them
//! apart is here, without `unsafe`, and is tested on any platform.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Protocol {
    Tcp,
    Udp,
}

impl Protocol {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tcp => "TCP",
            Self::Udp => "UDP",
        }
    }
}

/// Where a TCP connection is in its life. The order is the one the page sorts by: what waits for
/// others first, then what is in use, then what is on its way out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TcpState {
    Listen,
    SynSent,
    SynReceived,
    Established,
    CloseWait,
    FinWait1,
    FinWait2,
    Closing,
    LastAck,
    TimeWait,
    Closed,
}

impl TcpState {
    /// `dwState` of a `MIB_TCPROW`.
    fn from_mib(v: u32) -> Self {
        match v {
            2 => Self::Listen,
            3 => Self::SynSent,
            4 => Self::SynReceived,
            5 => Self::Established,
            6 => Self::FinWait1,
            7 => Self::FinWait2,
            8 => Self::CloseWait,
            9 => Self::Closing,
            10 => Self::LastAck,
            11 => Self::TimeWait,
            _ => Self::Closed,
        }
    }

    /// In plain words.
    pub fn label(self) -> &'static str {
        match self {
            Self::Listen => "Listening",
            Self::SynSent | Self::SynReceived => "Connecting",
            Self::Established => "Connected",
            Self::CloseWait | Self::FinWait1 | Self::FinWait2 | Self::Closing | Self::LastAck | Self::TimeWait => {
                "Closing"
            }
            Self::Closed => "Closed",
        }
    }

    /// As `netstat` names it.
    pub fn netstat(self) -> &'static str {
        match self {
            Self::Listen => "LISTENING",
            Self::SynSent => "SYN_SENT",
            Self::SynReceived => "SYN_RECEIVED",
            Self::Established => "ESTABLISHED",
            Self::CloseWait => "CLOSE_WAIT",
            Self::FinWait1 => "FIN_WAIT_1",
            Self::FinWait2 => "FIN_WAIT_2",
            Self::Closing => "CLOSING",
            Self::LastAck => "LAST_ACK",
            Self::TimeWait => "TIME_WAIT",
            Self::Closed => "CLOSED",
        }
    }
}

/// One line of the Connections page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Connection {
    /// 0 when the program is gone and only Windows still holds the port for a while.
    pub pid: u32,
    pub protocol: Protocol,
    pub local: SocketAddr,
    /// The other end. `None` for a listening port and for UDP, which has no fixed other end.
    pub remote: Option<SocketAddr>,
    /// `None` for UDP.
    pub state: Option<TcpState>,
}

impl Connection {
    /// The same connection in a later reading, whatever became of its state.
    pub fn same(&self, other: &Self) -> bool {
        (self.pid, self.protocol, self.local, self.remote) == (other.pid, other.protocol, other.local, other.remote)
    }

    /// Waits for others: a listening TCP port, or any open UDP port.
    pub fn is_open_port(&self) -> bool {
        matches!(self.state, None | Some(TcpState::Listen))
    }

    /// Who can reach an open port, going by the address it is on (a firewall may still say no).
    pub fn reach(&self) -> Reach {
        match self.local.ip() {
            ip if ip.is_loopback() => Reach::ThisPc,
            ip if ip.is_unspecified() => Reach::AnyAddress,
            _ => Reach::OneAddress,
        }
    }

    /// "TCP 127.0.0.1:3000", or with the other end behind an arrow.
    pub fn to_text(&self) -> String {
        match self.remote {
            Some(r) => format!("{} {} -> {r}", self.protocol.label(), self.local),
            None => format!("{} {}", self.protocol.label(), self.local),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    ThisPc,
    OneAddress,
    AnyAddress,
}

/// The four tables, in the shapes `GetExtendedTcpTable` (`TCP_TABLE_OWNER_PID_ALL`) and
/// `GetExtendedUdpTable` (`UDP_TABLE_OWNER_PID`) write them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Table {
    Tcp4,
    Tcp6,
    Udp4,
    Udp6,
}

impl Table {
    pub const ALL: [Table; 4] = [Table::Tcp4, Table::Tcp6, Table::Udp4, Table::Udp6];

    /// 32-bit words in one row.
    fn row(self) -> usize {
        match self {
            // State, local address and port, remote address and port, PID.
            Self::Tcp4 => 6,
            // Local address (4), scope and port, remote the same, state, PID.
            Self::Tcp6 => 14,
            // Local address and port, PID.
            Self::Udp4 => 3,
            // Local address (4), scope, port, PID.
            Self::Udp6 => 7,
        }
    }

    /// Takes a table apart: the count of rows, then the rows. A count larger than what is there
    /// gives the rows that are there.
    pub fn parse(self, words: &[u32]) -> Vec<Connection> {
        let Some((&count, rows)) = words.split_first() else {
            return Vec::new();
        };
        rows.chunks_exact(self.row()).take(count as usize).map(|r| self.connection(r)).collect()
    }

    fn connection(self, r: &[u32]) -> Connection {
        match self {
            Self::Tcp4 => tcp(r[5], r[0], (v4(r[1]), port(r[2])), (v4(r[3]), port(r[4]))),
            Self::Tcp6 => tcp(r[13], r[12], (v6(&r[0..4]), port(r[5])), (v6(&r[6..10]), port(r[11]))),
            Self::Udp4 => udp(r[2], (v4(r[0]), port(r[1]))),
            Self::Udp6 => udp(r[6], (v6(&r[0..4]), port(r[5]))),
        }
    }
}

fn tcp(pid: u32, state: u32, local: (IpAddr, u16), remote: (IpAddr, u16)) -> Connection {
    let state = TcpState::from_mib(state);
    // A listening port has nobody at the other end; Windows leaves zeros or garbage there.
    let remote = (state != TcpState::Listen).then(|| remote.into());
    Connection { pid, protocol: Protocol::Tcp, local: local.into(), remote, state: Some(state) }
}

fn udp(pid: u32, local: (IpAddr, u16)) -> Connection {
    Connection { pid, protocol: Protocol::Udp, local: local.into(), remote: None, state: None }
}

/// Addresses are in network order: the bytes in memory are the address as it is written.
fn v4(word: u32) -> IpAddr {
    Ipv4Addr::from(word.to_ne_bytes()).into()
}

fn v6(words: &[u32]) -> IpAddr {
    let mut b = [0u8; 16];
    for (to, w) in b.chunks_exact_mut(4).zip(words) {
        to.copy_from_slice(&w.to_ne_bytes());
    }
    Ipv6Addr::from(b).into()
}

/// The first two bytes are the port in network order; the other two may hold anything.
fn port(word: u32) -> u16 {
    let [hi, lo, ..] = word.to_ne_bytes();
    u16::from_be_bytes([hi, lo])
}

/// What the search box asks of the Connections page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Search {
    All,
    /// `:3000`, `port:3000`: that port, at either end.
    Port(u16),
    /// `pid:1234`: one program.
    Pid(u32),
    /// `3000`: that port or that PID.
    Number(u32),
    /// Part of a program's name or of an address, in lower case.
    Text(String),
}

impl Search {
    pub fn parse(text: &str) -> Self {
        let t = text.trim().to_lowercase();
        if t.is_empty() {
            return Self::All;
        }
        if let Some(p) = Self::port_only(&t) {
            return Self::Port(p);
        }
        if let Some(p) = t.strip_prefix("pid:").and_then(|p| p.trim().parse().ok()) {
            return Self::Pid(p);
        }
        t.parse().map(Self::Number).unwrap_or(Self::Text(t))
    }

    /// The port in `:3000` or `port:3000`: a search that means a port on every page.
    pub fn port_only(text: &str) -> Option<u16> {
        let t = text.trim().to_lowercase();
        let digits = t.strip_prefix("port:").or_else(|| t.strip_prefix(':'))?.trim();
        // "+80" parses as a number too.
        digits.bytes().all(|b| b.is_ascii_digit()).then(|| digits.parse().ok())?
    }

    /// `:3000`, `port:3000` and `pid:1234` mean something on the Connections page alone: on any other
    /// they would find nothing.
    pub fn only_here(text: &str) -> bool {
        matches!(Self::parse(text), Self::Port(_) | Self::Pid(_))
    }

    /// Whether `c`, held by the program called `name`, is asked for.
    pub fn finds(&self, c: &Connection, name: &str) -> bool {
        let port = |p: u16| c.local.port() == p || c.remote.is_some_and(|r| r.port() == p);
        match self {
            Self::All => true,
            Self::Port(p) => port(*p),
            Self::Pid(pid) => c.pid == *pid,
            Self::Number(n) => c.pid == *n || u16::try_from(*n).is_ok_and(port),
            Self::Text(t) => {
                name.to_lowercase().contains(t.as_str())
                    || c.local.to_string().contains(t.as_str())
                    || c.remote.is_some_and(|r| r.to_string().contains(t.as_str()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(port: u16) -> u32 {
        let [hi, lo] = port.to_be_bytes();
        // Windows leaves the upper half undefined.
        u32::from_ne_bytes([hi, lo, 0xAB, 0xCD])
    }

    fn ip(a: [u8; 4]) -> u32 {
        u32::from_ne_bytes(a)
    }

    fn ip6(a: &str) -> [u32; 4] {
        let b = a.parse::<Ipv6Addr>().unwrap().octets();
        std::array::from_fn(|i| u32::from_ne_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]))
    }

    #[test]
    fn tcp4_rows() {
        let mut t = vec![2];
        t.extend([2, ip([0, 0, 0, 0]), net(3000), ip([9, 9, 9, 9]), net(7), 40]);
        t.extend([5, ip([192, 168, 1, 5]), net(50000), ip([1, 2, 3, 4]), net(443), 41]);
        // Room Windows asked for and did not use.
        t.extend([5; 9]);
        let v = Table::Tcp4.parse(&t);
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].pid, v[0].state, v[0].remote), (40, Some(TcpState::Listen), None));
        assert_eq!(v[0].local, "0.0.0.0:3000".parse().unwrap());
        assert!(v[0].is_open_port() && v[0].reach() == Reach::AnyAddress);
        assert_eq!(v[1].to_text(), "TCP 192.168.1.5:50000 -> 1.2.3.4:443");
        assert!(!v[1].is_open_port());
    }

    #[test]
    fn tcp6_rows() {
        let mut t = vec![1];
        t.extend(ip6("fe80::1"));
        t.extend([12, net(139)]);
        t.extend(ip6("2001:db8::2"));
        t.extend([0, net(8080), 8, 77]);
        let v = Table::Tcp6.parse(&t);
        assert_eq!(v.len(), 1);
        assert_eq!((v[0].pid, v[0].state), (77, Some(TcpState::CloseWait)));
        assert_eq!(v[0].to_text(), "TCP [fe80::1]:139 -> [2001:db8::2]:8080");
        assert_eq!(v[0].reach(), Reach::OneAddress);
    }

    #[test]
    fn udp_rows() {
        let v = Table::Udp4.parse(&[1, ip([127, 0, 0, 1]), net(5353), 9]);
        assert_eq!((v[0].pid, v[0].local), (9, "127.0.0.1:5353".parse().unwrap()));
        assert!(v[0].state.is_none() && v[0].is_open_port() && v[0].reach() == Reach::ThisPc);
        let mut t = vec![1];
        t.extend(ip6("::"));
        t.extend([0, net(500), 10]);
        assert_eq!(Table::Udp6.parse(&t)[0].to_text(), "UDP [::]:500");
    }

    #[test]
    fn short_and_empty_tables() {
        for t in Table::ALL {
            assert!(t.parse(&[]).is_empty());
            assert!(t.parse(&[0]).is_empty());
            // Says five rows, holds none whole.
            assert!(t.parse(&[5, 1, 2]).is_empty());
        }
    }

    #[test]
    fn search() {
        assert_eq!(Search::parse("  "), Search::All);
        assert_eq!(Search::parse(":3000"), Search::Port(3000));
        assert_eq!(Search::parse("Port: 443"), Search::Port(443));
        assert_eq!(Search::parse("pid:12"), Search::Pid(12));
        assert_eq!(Search::parse("3000"), Search::Number(3000));
        assert_eq!(Search::parse("Node"), Search::Text("node".into()));
        for t in ["3000", ":", ":+80", ":70000", ":abc", "a:80", "port", "::1"] {
            assert_eq!(Search::port_only(t), None, "{t}");
        }

        for t in [":3000", " port:443 ", "pid:12"] {
            assert!(Search::only_here(t), "{t}");
        }
        for t in ["", "3000", "node", ":", "pid:", "1.2.3.4"] {
            assert!(!Search::only_here(t), "{t}");
        }

        let c = Table::Tcp4.parse(&[1, 5, ip([10, 0, 0, 2]), net(50123), ip([1, 2, 3, 4]), net(443), 3000])[0];
        let finds = |s: &str| Search::parse(s).finds(&c, "Node.exe");
        for s in ["", ":443", ":50123", "443", "3000", "pid:3000", "node", "1.2.3", "10.0.0.2:5"] {
            assert!(finds(s), "{s}");
        }
        for s in [":3000", "pid:443", "44", "chrome", "9.9"] {
            assert!(!finds(s), "{s}");
        }
    }

    #[test]
    fn same_connection_later() {
        let mut row = [1, 5, ip([10, 0, 0, 2]), net(50123), ip([1, 2, 3, 4]), net(443), 3000];
        let a = Table::Tcp4.parse(&row)[0];
        row[1] = 8;
        let b = Table::Tcp4.parse(&row)[0];
        assert!(a.same(&b) && a != b);
        row[6] = 3001;
        assert!(!a.same(&Table::Tcp4.parse(&row)[0]));
    }
}
