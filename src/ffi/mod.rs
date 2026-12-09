//! Bash 5+ dynamically loadable builtin (`enable -f`) and GNU Readline hooks.
//!
//! All Bash and Readline symbols are resolved at runtime via `dlsym(RTLD_DEFAULT, ...)` so one
//! shared object works across distros that link `libreadline.so` dynamically (Arch, Homebrew) and
//! distros that bundle Readline statically inside `/bin/bash` (Debian, Ubuntu, Amazon Linux 2023).

mod commands;
mod help_probe;
mod keys;
mod pickers;
mod redisplay;
mod state;
mod symbols;
mod tty;

use std::ffi::{CStr, c_char, c_int};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

use commands::{dispatch_subcommand, unload_lumos};
use symbols::EXECUTION_FAILURE;

const BUILTIN_ENABLED: c_int = 0x01;

#[repr(C)]
pub struct WordDesc {
    pub word: *mut c_char,
    pub flags: c_int,
}

#[repr(C)]
pub struct WordList {
    pub next: *mut Self,
    pub word: *mut WordDesc,
}

type BuiltinFn = unsafe extern "C" fn(*mut WordList) -> c_int;

#[repr(C)]
pub struct BashBuiltin {
    pub name: *const c_char,
    pub function: BuiltinFn,
    pub flags: c_int,
    pub long_doc: *const *const c_char,
    pub short_doc: *const c_char,
    pub handle: *const c_char,
}

#[allow(unsafe_code)]
unsafe impl Sync for BashBuiltin {}

#[repr(C)]
struct NullTermDocs([*const c_char; 5]);

#[allow(unsafe_code)]
unsafe impl Sync for NullTermDocs {}

static LONG_DOC: NullTermDocs = NullTermDocs([
    c"Attach native ghost autosuggestions, inline fuzzy suggestions, syntax".as_ptr(),
    c"highlighting, and native fuzzy pickers (Ctrl+R, Tab, Shift+Tab) to Readline.".as_ptr(),
    c"".as_ptr(),
    c"Subcommands: init | reload | status | doctor | config <default|diff|sync> | import-history [PATH] | dedup-history [PATH]"
        .as_ptr(),
    ptr::null(),
]);

#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub static mut lumos_struct: BashBuiltin = BashBuiltin {
    name: c"lumos".as_ptr(),
    function: lumos_builtin,
    flags: BUILTIN_ENABLED,
    long_doc: LONG_DOC.0.as_ptr(),
    short_doc: c"lumos [init | reload | status | doctor | config <default|diff|sync> | import-history [PATH] | dedup-history [PATH]]"
        .as_ptr(),
    handle: ptr::null(),
};

/// Entry point invoked by Bash when `lumos` runs after `enable -f`.
///
/// # Safety
///
/// `list` must be either null or a valid Bash `WORD_LIST` linked list for the duration of the call.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumos_builtin(list: *mut WordList) -> c_int {
    catch_unwind(AssertUnwindSafe(|| {
        let args = unsafe { collect_word_list(list) };
        dispatch_subcommand(&args)
    }))
    .unwrap_or(EXECUTION_FAILURE)
}

/// Lifecycle hook invoked by Bash when `enable -d lumos` unloads the builtin.
/// Restores stock Readline hooks and keybindings before `dlclose`.
///
/// # Safety
///
/// Invoked by Bash's builtin unload machinery with a null or valid C string pointer.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumos_builtin_unload(_name: *const c_char) {
    let _ = catch_unwind(AssertUnwindSafe(unload_lumos));
}

#[allow(unsafe_code)]
unsafe fn collect_word_list(mut list: *mut WordList) -> Vec<String> {
    let mut args = Vec::new();
    while !list.is_null() {
        let desc = unsafe { (*list).word };
        if !desc.is_null() && unsafe { !(*desc).word.is_null() } {
            let s = unsafe { CStr::from_ptr((*desc).word) }
                .to_string_lossy()
                .into_owned();
            args.push(s);
        }
        list = unsafe { (*list).next };
    }
    args
}
