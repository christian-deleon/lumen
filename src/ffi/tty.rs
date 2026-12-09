//! Raw `/dev/tty` event loop and Readline terminal handoff for inline native pickers.

#![allow(unsafe_code)]

use std::ffi::c_int;
use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::sync::mpsc::{Receiver, TryRecvError};

use crate::config::ColorsConfig;
use crate::highlight::HighlightEnv;
use crate::picker::{PickerAction, PickerItem, PickerState, parse_key, render_picker_frame};

use super::redisplay::suppress_ghost_and_redisplay;
use super::symbols::Symbols;

struct RawModeGuard {
    fd: c_int,
    orig: libc::termios,
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSANOW, &raw const self.orig);
        }
    }
}

fn tty_winsize(fd: c_int) -> (usize, usize) {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) };
    if rc == 0 && ws.ws_col >= 20 && ws.ws_row >= 6 {
        (usize::from(ws.ws_col), usize::from(ws.ws_row))
    } else {
        (80, 24)
    }
}

/// Wipe ghost text, hand the terminal back to cooked mode, run `f`, and re-prep Readline even on unwind.
pub(super) fn with_cooked_tty<T>(sym: &Symbols, f: impl FnOnce() -> T) -> T {
    struct TermPrepGuard<'a>(&'a Symbols);
    impl Drop for TermPrepGuard<'_> {
        fn drop(&mut self) {
            let prep =
                unsafe { (*self.0.rl_prep_term_function).unwrap_or(self.0.rl_prep_terminal) };
            unsafe { prep(1) };
        }
    }

    suppress_ghost_and_redisplay();
    let deprep = unsafe { (*sym.rl_deprep_term_function).unwrap_or(sym.rl_deprep_terminal) };
    unsafe { deprep() };
    let _prep_guard = TermPrepGuard(sym);
    f()
}

pub(super) fn run_native_picker<F>(
    picker: &mut PickerState,
    env: Option<&dyn HighlightEnv>,
    colors: Option<&ColorsConfig>,
    incoming: Option<&Receiver<PickerItem>>,
    mut on_delete: F,
) -> Option<String>
where
    F: FnMut(&str),
{
    let mut tty = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .ok()?;
    let fd = tty.as_raw_fd();
    let _guard = enter_raw_mode(fd)?;

    let (_, init_rows) = tty_winsize(fd);
    let drawer_height = init_rows.saturating_sub(3).clamp(6, 16);
    reserve_drawer_rows(&mut tty, drawer_height);

    let mut result = None;
    let mut read_buf = [0u8; 64];

    'event_loop: loop {
        drain_incoming_items(picker, incoming);

        let (cols, rows) = tty_winsize(fd);
        let cur_height = drawer_height.min(rows.saturating_sub(2).max(5));
        let frame = render_picker_frame(picker, cols, cur_height, env, colors);
        if tty.write_all(frame.as_bytes()).is_err() || tty.flush().is_err() {
            break;
        }

        if incoming.is_some() && picker.loading {
            match poll_tty_readable(fd, 50) {
                PollResult::Timeout => continue,
                PollResult::Ready => {}
                PollResult::Error => break 'event_loop,
            }
        }

        let Some(n) = read_tty_chunk(fd, &mut read_buf) else {
            break 'event_loop;
        };
        if n == 0 {
            break;
        }

        let page_size = cur_height.saturating_sub(4).max(1);
        if let DispatchOutcome::Finish(outcome) =
            dispatch_keys(picker, &read_buf[..n], page_size, &mut on_delete)
        {
            result = outcome;
            break 'event_loop;
        }
    }

    // Erase the inline drawer and return cursor to the prompt line directly above row 0.
    let _ = tty.write_all(b"\r\x1b[J\x1b[1A\r");
    let _ = tty.flush();
    result
}

fn enter_raw_mode(fd: c_int) -> Option<RawModeGuard> {
    let mut orig: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &raw mut orig) } != 0 {
        return None;
    }
    let mut raw = orig;
    unsafe {
        libc::cfmakeraw(&raw mut raw);
    }
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw const raw) } != 0 {
        return None;
    }
    Some(RawModeGuard { fd, orig })
}

fn reserve_drawer_rows(tty: &mut fs::File, drawer_height: usize) {
    let mut reserve = String::with_capacity(drawer_height * 2 + 16);
    for _ in 0..drawer_height {
        reserve.push_str("\r\n");
    }
    if drawer_height > 1 {
        let up = drawer_height - 1;
        let _ = write!(reserve, "\x1b[{up}A\r");
    } else {
        reserve.push('\r');
    }
    let _ = tty.write_all(reserve.as_bytes());
    let _ = tty.flush();
}

fn drain_incoming_items(picker: &mut PickerState, incoming: Option<&Receiver<PickerItem>>) {
    let Some(rx) = incoming else {
        return;
    };
    if !picker.loading {
        return;
    }
    let mut batch = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(item) => batch.push(item),
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                picker.loading = false;
                break;
            }
        }
    }
    if !batch.is_empty() {
        picker.push_tree_items(batch);
    }
}

enum PollResult {
    Ready,
    Timeout,
    Error,
}

fn poll_tty_readable(fd: c_int, timeout_ms: c_int) -> PollResult {
    // Use `select(2)` when `fd < FD_SETSIZE` because macOS `poll(2)` on `/dev/tty`
    // immediately returns `POLLNVAL` instead of waiting for readability.
    if fd >= 0 && usize::try_from(fd).is_ok_and(|u| u < libc::FD_SETSIZE) {
        let mut rfds: libc::fd_set = unsafe { std::mem::zeroed() };
        unsafe {
            libc::FD_ZERO(&raw mut rfds);
            libc::FD_SET(fd, &raw mut rfds);
        }
        let clamped_ms = timeout_ms.max(0);
        #[allow(clippy::useless_conversion)]
        let mut tv = libc::timeval {
            tv_sec: libc::time_t::from(clamped_ms / 1000),
            tv_usec: libc::suseconds_t::from((clamped_ms % 1000) * 1000),
        };
        let rc = unsafe {
            libc::select(
                fd + 1,
                &raw mut rfds,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut tv,
            )
        };
        return if rc > 0 {
            if unsafe { libc::FD_ISSET(fd, &raw const rfds) } {
                PollResult::Ready
            } else {
                PollResult::Timeout
            }
        } else if rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            PollResult::Timeout
        } else {
            PollResult::Error
        };
    }

    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let prc = unsafe { libc::poll(&raw mut pfd, 1, timeout_ms) };
    if prc > 0 {
        if (pfd.revents & libc::POLLIN) != 0 {
            PollResult::Ready
        } else if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            PollResult::Error
        } else {
            PollResult::Timeout
        }
    } else if prc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
        PollResult::Timeout
    } else {
        PollResult::Error
    }
}

fn read_tty_chunk(fd: c_int, buf: &mut [u8]) -> Option<usize> {
    loop {
        let r = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if r < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return None;
        }
        return Some(usize::try_from(r).unwrap_or(0));
    }
}

enum DispatchOutcome {
    Continue,
    Finish(Option<String>),
}

fn dispatch_keys<F>(
    picker: &mut PickerState,
    bytes: &[u8],
    page_size: usize,
    on_delete: &mut F,
) -> DispatchOutcome
where
    F: FnMut(&str),
{
    let mut offset = 0usize;
    while offset < bytes.len() {
        let Some((key, consumed)) = parse_key(&bytes[offset..]) else {
            break;
        };
        offset += consumed.max(1);
        match picker.handle_key(key, page_size) {
            PickerAction::Continue => {}
            PickerAction::Delete(cmd) => on_delete(&cmd),
            PickerAction::Accept(cmd) => return DispatchOutcome::Finish(Some(cmd)),
            PickerAction::Cancel => return DispatchOutcome::Finish(None),
        }
    }
    DispatchOutcome::Continue
}
