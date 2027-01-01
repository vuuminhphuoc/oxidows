//! The TCP and UDP tables with the process behind every line, for the Connections page. Needs no
//! administrator rights.

use std::io;
use std::ptr::null_mut;

use taskmgr_core::connections::{Connection, Table};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};

const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

/// One call: fills `buf`, or says in `size` (bytes) how much room the table needs.
fn call(table: Table, buf: Option<&mut [u32]>, size: &mut u32) -> u32 {
    let family = u32::from(if matches!(table, Table::Tcp4 | Table::Udp4) { AF_INET } else { AF_INET6 });
    let ptr = match buf {
        Some(b) => {
            *size = (b.len() * 4) as u32;
            b.as_mut_ptr().cast()
        }
        None => {
            *size = 0;
            null_mut()
        }
    };
    // SAFETY: `ptr` is null with a size of 0, or valid for writes of `size` bytes and aligned for
    // the tables, whose fields are all 32-bit or bytes.
    unsafe {
        match table {
            Table::Tcp4 | Table::Tcp6 => GetExtendedTcpTable(ptr, size, 0, family, TCP_TABLE_OWNER_PID_ALL, 0),
            Table::Udp4 | Table::Udp6 => GetExtendedUdpTable(ptr, size, 0, family, UDP_TABLE_OWNER_PID, 0),
        }
    }
}

fn read(table: Table) -> io::Result<Vec<Connection>> {
    let mut size = 0;
    let mut err = call(table, None, &mut size);
    // The table can grow between two calls: ask again with some room to spare.
    for _ in 0..5 {
        if err != ERROR_INSUFFICIENT_BUFFER {
            break;
        }
        let mut buf = vec![0u32; (size as usize).div_ceil(4) + 512];
        err = call(table, Some(&mut buf), &mut size);
        if err == 0 {
            return Ok(table.parse(&buf));
        }
    }
    if err == 0 { Ok(Vec::new()) } else { Err(io::Error::from_raw_os_error(err as i32)) }
}

/// Every TCP connection, listening TCP port and open UDP port of this PC. A PC without IPv6 (or
/// without IPv4) gives the tables it has; an error only when none could be read.
pub fn list_connections() -> io::Result<Vec<Connection>> {
    let mut out = Vec::new();
    let mut failed = None;
    let mut read_one = false;
    for t in Table::ALL {
        match read(t) {
            Ok(v) => {
                read_one = true;
                out.extend(v);
            }
            Err(e) => failed = Some(e),
        }
    }
    match failed {
        Some(e) if !read_one => Err(e),
        _ => Ok(out),
    }
}
