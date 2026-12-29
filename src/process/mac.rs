//! The processes of a Mac, as its system gives them. There is no `/proc`, and `ps` is one more program to
//! start: with that, a look four times a second holds up everything that an agent says.
// shortcut: the system tells only about the user's own processes, so what a `sudo` in the middle has started
// is found by its session alone; ask with `PROC_PIDT_SHORTBSDINFO` as well if one is ever missed.

use std::ffi::{CStr, c_char, c_int};
use std::mem::MaybeUninit;
use std::ptr::null_mut;

use super::{Process, guard};

/// Room for those that start while they are counted.
const MORE: usize = 64;

pub(super) fn numbers() -> Vec<i32> {
    // SAFETY: without a buffer it only counts them.
    let count = unsafe { libc::proc_listallpids(null_mut(), 0) };
    let mut numbers = vec![0_i32; usize::try_from(count).unwrap_or(0) + MORE];
    // SAFETY: the buffer is as long as is said.
    let count = unsafe {
        libc::proc_listallpids(numbers.as_mut_ptr().cast(), size(size_of_val(&numbers[..])))
    };
    numbers.truncate(usize::try_from(count).unwrap_or(0));
    numbers
}

/// `None` when it has ended, also when nobody has waited for it yet.
pub(super) fn look_at(pid: i32) -> Option<Process> {
    let mut about = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let length = size(size_of::<libc::proc_bsdinfo>());
    // SAFETY: the buffer is as long as is said.
    let written = unsafe {
        let about = about.as_mut_ptr().cast();
        libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, about, length)
    };
    if written != length {
        return None;
    }
    // SAFETY: all of it was written, and any bytes are such numbers.
    let about = unsafe { about.assume_init() };
    let name = Some(text(&about.pbi_name)).filter(|name| !name.is_empty());
    Some(Process {
        pid,
        parent: about.pbi_ppid.try_into().ok()?,
        // SAFETY: takes a plain integer. -1 when it has ended meanwhile, which is nobody's.
        session: unsafe { libc::getsid(pid) },
        started: format!("{}.{:06}", about.pbi_start_tvsec, about.pbi_start_tvusec),
        name: name.unwrap_or_else(|| text(&about.pbi_comm)),
        ..Process::default()
    })
}

/// It has the same name as any Varuna, so what it was started with decides.
pub(super) fn is_guard(process: &Process) -> bool {
    arguments(process.pid).last().map(Vec::as_slice) == Some(guard::ARGUMENT.as_bytes())
}

/// None when it has ended or belongs to another user.
fn arguments(pid: i32) -> Vec<Vec<u8>> {
    // SAFETY: always succeeds, and changes nothing.
    let longest = unsafe { libc::sysconf(libc::_SC_ARG_MAX) };
    let mut raw = vec![0_u8; usize::try_from(longest).unwrap_or(0)];
    let mut length = raw.len();
    let mut what = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    // SAFETY: both buffers are as long as is said, and nothing is set.
    let failed = unsafe {
        let (what, count) = (what.as_mut_ptr(), 3);
        libc::sysctl(
            what,
            count,
            raw.as_mut_ptr().cast(),
            &raw mut length,
            null_mut(),
            0,
        )
    };
    if failed != 0 {
        return Vec::new();
    }
    raw.truncate(length);
    // How many there are, the program's path, zeros up to a full word, and then each with a zero behind it.
    let Some((count, rest)) = raw.split_first_chunk() else {
        return Vec::new();
    };
    let count = usize::try_from(c_int::from_ne_bytes(*count)).unwrap_or(0);
    let path = rest
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(rest.len());
    let zeros = rest[path..].iter().take_while(|byte| **byte == 0).count();
    let each = rest[path + zeros..].split(|byte| *byte == 0);
    each.take(count).map(<[u8]>::to_vec).collect()
}

fn size(bytes: usize) -> c_int {
    c_int::try_from(bytes).unwrap_or(c_int::MAX)
}

fn text(field: &[c_char]) -> String {
    let bytes: Vec<u8> = field.iter().map(|letter| letter.to_ne_bytes()[0]).collect();
    let text = CStr::from_bytes_until_nul(&bytes).unwrap_or_default();
    text.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    #[test]
    fn a_process_is_known_by_its_parent_its_start_and_its_name_until_it_ends() {
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id().try_into().unwrap();
        let about = look_at(pid).unwrap();
        assert!(numbers().contains(&pid));
        assert_eq!(about.parent, i32::try_from(std::process::id()).unwrap());
        assert_eq!(about.name, "sleep");
        assert_eq!(look_at(pid), Some(about));
        assert_eq!(arguments(pid), [b"sleep".to_vec(), b"30".to_vec()]);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(look_at(pid), None);
    }

    #[test]
    fn only_what_was_started_as_a_guard_is_one() {
        for (last, is_one) in [(guard::ARGUMENT, true), ("other", false)] {
            let mut child = Command::new("sh")
                .args(["-c", "read line; exit", "varuna", last])
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let about = look_at(child.id().try_into().unwrap()).unwrap();
            assert_eq!(is_guard(&about), is_one, "{last}");
            drop(child.stdin.take());
            child.wait().unwrap();
        }
    }
}
