//! The few things only macOS can tell us.

use memory_broker::Pressure;
use std::ffi::CStr;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::Duration;

fn sysctl<T: Default + Copy>(name: &CStr) -> Option<T> {
    let mut value = T::default();
    let mut size = size_of::<T>();
    // SAFETY: `value` is a plain number of `size` bytes, and macOS writes at
    // most that many. Callers only use integer types.
    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&raw mut value).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (result == 0 && size == size_of::<T>()).then_some(value)
}

pub fn physical_memory() -> u64 {
    sysctl::<u64>(c"hw.memsize").unwrap_or(8 << 30)
}

pub fn memory_pressure() -> Pressure {
    match sysctl::<i32>(c"kern.memorystatus_vm_pressure_level") {
        Some(4) => Pressure::Critical,
        Some(2) => Pressure::Warning,
        _ => Pressure::Normal,
    }
}

pub fn this_user() -> u32 {
    // SAFETY: this call has no arguments and can't fail.
    unsafe { libc::geteuid() }
}

pub fn user_of(stream: &UnixStream) -> io::Result<u32> {
    let (mut user, mut group) = (0, 0);
    // SAFETY: the descriptor is open, and both pointers are to local numbers.
    match unsafe { libc::getpeereid(stream.as_raw_fd(), &mut user, &mut group) } {
        0 => Ok(user),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Whether an app wants to connect. Gives up after `wait`, so the caller can
/// stop even if the socket's file is gone and nobody can connect any more.
pub fn wait_for_connection(listener: &UnixListener, wait: Duration) -> bool {
    let mut waiting = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let wait = i32::try_from(wait.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: `waiting` is one valid entry, and the listener keeps it open.
    unsafe { libc::poll(&raw mut waiting, 1, wait) > 0 }
}
