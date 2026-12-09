## Summary

- What does this change do and why?

## Verification

- [ ] `just check` passes (`fmt`, `clippy -D warnings`, `nextest`, doctests)
- [ ] New or updated unit tests (and `tests/bash_pty.rs` coverage for FFI/Readline changes)
- [ ] Verified in an interactive Bash 5+ shell (if UI/keybinding/theme behavior changed)
- [ ] `unsafe` remains confined to `src/ffi/` with `catch_unwind` on all `extern "C"` boundaries
