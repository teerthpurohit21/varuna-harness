//! Which programs have a window: those that hold a connection to a display server. That they could open one
//! says nothing, since `ffmpeg` and ImageMagick load the same libraries.

use std::collections::{HashMap, HashSet};
use std::io::{Error, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

/// From linux/sock_diag.h and linux/unix_diag.h, see sock_diag(7).
const ABOUT_A_FAMILY: u16 = 20;
const SHOW_NAME: u32 = 1;
const SHOW_PEER: u32 = 4;
const NAME: u16 = 0;
const PEER: u16 = 2;
/// The kernel's own header, and the part of its answer about a socket that is always there.
const HEADER: usize = 16;
const ABOUT: usize = 16;

/// The numbers of the sockets that are connected to a display.
pub(super) fn connected() -> Result<HashSet<u32>> {
    // SAFETY: takes plain integers. A number that is not negative is a new file of ours.
    let socket = unsafe {
        let kind = libc::SOCK_DGRAM | libc::SOCK_CLOEXEC;
        match libc::socket(libc::AF_NETLINK, kind, libc::NETLINK_SOCK_DIAG) {
            -1 => return Err(Error::last_os_error()),
            socket => OwnedFd::from_raw_fd(socket),
        }
    };
    let question = question();
    // SAFETY: the buffer is as long as is said.
    let sent = unsafe {
        let (start, length) = (question.as_ptr().cast(), question.len());
        libc::send(socket.as_raw_fd(), start, length, 0)
    };
    if sent < 0 {
        return Err(Error::last_os_error());
    }
    let mut sockets = Sockets::default();
    let mut answer = vec![0_u8; 64 << 10];
    loop {
        // SAFETY: as above.
        let read = unsafe {
            let (start, length) = (answer.as_mut_ptr().cast(), answer.len());
            libc::recv(socket.as_raw_fd(), start, length, 0)
        };
        let read = usize::try_from(read).map_err(|_| Error::last_os_error())?;
        if read == 0 || sockets.learn(&answer[..read]) {
            return Ok(sockets.of_displays());
        }
    }
}

/// About all sockets with a file name: that name, and which socket is at the other end.
fn question() -> Vec<u8> {
    let flags = (libc::NLM_F_REQUEST | libc::NLM_F_DUMP) as u16;
    let mut ask = Vec::new();
    ask.extend(40_u32.to_ne_bytes());
    ask.extend(ABOUT_A_FAMILY.to_ne_bytes());
    ask.extend(flags.to_ne_bytes());
    // Which question this is, and who asks.
    ask.extend([0; 8]);
    ask.extend([libc::AF_UNIX as u8, 0, 0, 0]);
    // In any state, and any number.
    ask.extend(u32::MAX.to_ne_bytes());
    ask.extend(0_u32.to_ne_bytes());
    ask.extend((SHOW_NAME | SHOW_PEER).to_ne_bytes());
    ask.extend([0xff; 8]);
    ask
}

#[derive(Default)]
struct Sockets {
    /// The sockets of display servers.
    displays: HashSet<u32>,
    /// Which one is at the other end of each.
    peers: HashMap<u32, u32>,
}

impl Sockets {
    /// True when that was all.
    fn learn(&mut self, mut answer: &[u8]) -> bool {
        while let (Some(length), Some(kind)) = (number(answer, 0), short(answer, 4)) {
            let length = length as usize;
            if kind != ABOUT_A_FAMILY || length < HEADER + ABOUT || length > answer.len() {
                // The end, or an error.
                return true;
            }
            self.learn_one(&answer[HEADER..length]);
            answer = answer.get(padded(length)..).unwrap_or_default();
        }
        false
    }

    fn learn_one(&mut self, about: &[u8]) {
        let Some(own) = number(about, 4) else {
            return;
        };
        let mut rest = &about[ABOUT..];
        while let (Some(length), Some(kind)) = (short(rest, 0), short(rest, 2)) {
            let Some(value) = rest.get(4..usize::from(length)) else {
                return;
            };
            match kind {
                NAME if is_display(value) => drop(self.displays.insert(own)),
                PEER => drop(number(value, 0).map(|peer| self.peers.insert(own, peer))),
                _ => {}
            }
            rest = rest.get(padded(length.into())..).unwrap_or_default();
        }
    }

    fn of_displays(&self) -> HashSet<u32> {
        let ends = self.peers.iter();
        let ends = ends.filter(|(_, peer)| self.displays.contains(peer));
        ends.map(|(own, _)| *own).collect()
    }
}

/// A name without a file begins with a zero, and one with a file ends with one.
fn is_display(name: &[u8]) -> bool {
    let name = String::from_utf8_lossy(name);
    let name = name.trim_matches('\0');
    let file = name.rsplit('/').next().unwrap_or_default();
    name.starts_with("/tmp/.X11-unix/X") || file.starts_with("wayland-")
}

fn padded(length: usize) -> usize {
    length.next_multiple_of(4)
}

fn number(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..at + 4)?;
    Some(u32::from_ne_bytes(bytes.try_into().ok()?))
}

fn short(bytes: &[u8], at: usize) -> Option<u16> {
    let bytes = bytes.get(at..at + 2)?;
    Some(u16::from_ne_bytes(bytes.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::{UnixListener, UnixStream};

    use super::*;

    fn inode(socket: &impl AsRawFd) -> u32 {
        let file = format!("/proc/self/fd/{}", socket.as_raw_fd());
        std::fs::metadata(file).unwrap().ino().try_into().unwrap()
    }

    #[test]
    fn only_who_is_connected_to_a_display_has_a_window() {
        let dir = tempfile::tempdir().unwrap();
        let open = |name: &str| UnixListener::bind(dir.path().join(name)).unwrap();
        let (display, other) = (open("wayland-7"), open("bus"));
        let connect = |name: &str| UnixStream::connect(dir.path().join(name)).unwrap();
        let (window, plain) = (connect("wayland-7"), connect("bus"));
        let server = display.accept().unwrap().0;
        let connected = connected().unwrap();
        assert!(connected.contains(&inode(&window)));
        for socket in [
            inode(&plain),
            inode(&server),
            inode(&display),
            inode(&other),
        ] {
            assert!(!connected.contains(&socket));
        }
    }

    #[test]
    fn a_display_is_told_by_the_name_of_its_socket() {
        for name in [
            "/run/user/1000/wayland-0\0",
            "/tmp/.X11-unix/X0",
            "\0/tmp/.X11-unix/X1",
        ] {
            assert!(is_display(name.as_bytes()), "{name:?}");
        }
        for name in ["/run/user/1000/bus", "/tmp/tmux-1000/default", "\0", ""] {
            assert!(!is_display(name.as_bytes()), "{name:?}");
        }
    }
}
