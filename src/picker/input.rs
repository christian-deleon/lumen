//! Raw TTY byte-stream key parser for the inline picker.

use super::PickerKey;

/// Parse one key event from a raw TTY input buffer, returning `(key, bytes_consumed)`.
pub fn parse_key(buf: &[u8]) -> Option<(PickerKey, usize)> {
    let &first = buf.first()?;
    match first {
        b'\r' => Some((PickerKey::Enter, 1)),
        b'\t' => Some((PickerKey::TabNext, 1)),
        0x03 | 0x07 => Some((PickerKey::Cancel, 1)), // Ctrl+C, Ctrl+G
        0x7f | 0x08 => Some((PickerKey::Backspace, 1)),
        0x17 => Some((PickerKey::DeleteWord, 1)), // Ctrl+W
        0x15 => Some((PickerKey::ClearQuery, 1)), // Ctrl+U
        0x01 => Some((PickerKey::Home, 1)),       // Ctrl+A
        0x02 => Some((PickerKey::Left, 1)),       // Ctrl+B
        0x05 => Some((PickerKey::End, 1)),        // Ctrl+E
        0x06 => Some((PickerKey::Right, 1)),      // Ctrl+F
        0x10 | 0x0b => Some((PickerKey::Up, 1)),  // Ctrl+P, Ctrl+K
        0x0e | 0x0a | 0x12 => Some((PickerKey::Down, 1)), // Ctrl+N, Ctrl+J, Ctrl+R
        0x13 => Some((PickerKey::CycleSort, 1)),  // Ctrl+S
        0x04 => Some((PickerKey::ToggleScope, 1)), // Ctrl+D
        0x14 => Some((PickerKey::ToggleSource, 1)), // Ctrl+T
        0x18 => Some((PickerKey::DeleteEntry, 1)), // Ctrl+X
        0x1b => parse_escape_seq(buf),
        b if b < 0x20 => Some((PickerKey::Noop, 1)),
        _ => {
            let s = std::str::from_utf8(buf).ok().or_else(|| {
                // Handle partial UTF-8 tail: decode first valid char from prefix up to 4 bytes.
                let max_len = buf.len().min(4);
                (1..=max_len)
                    .rev()
                    .find_map(|len| std::str::from_utf8(&buf[..len]).ok())
            })?;
            let ch = s.chars().next()?;
            Some((PickerKey::Char(ch), ch.len_utf8()))
        }
    }
}

fn parse_escape_seq(buf: &[u8]) -> Option<(PickerKey, usize)> {
    if buf.len() == 1 {
        return Some((PickerKey::Cancel, 1));
    }
    match buf[1] {
        b'd' | b'D' => Some((PickerKey::DeleteEntry, 2)), // Alt+D
        0x7f | 0x08 => Some((PickerKey::DeleteWord, 2)),  // Alt+Backspace
        b'b' | b'B' => Some((PickerKey::Left, 2)),        // Alt+B
        b'f' | b'F' => Some((PickerKey::Right, 2)),       // Alt+F
        b'[' => {
            let &code = buf.get(2)?;
            match code {
                b'A' => Some((PickerKey::Up, 3)),
                b'B' => Some((PickerKey::Down, 3)),
                b'C' => Some((PickerKey::Right, 3)),
                b'D' => Some((PickerKey::Left, 3)),
                b'H' => Some((PickerKey::Home, 3)),
                b'F' => Some((PickerKey::End, 3)),
                b'Z' => Some((PickerKey::TabPrev, 3)),
                b'1' if buf.get(3) == Some(&b'~') => Some((PickerKey::Home, 4)),
                b'1' if buf.get(3) == Some(&b';') && buf.len() >= 6 => match buf[5] {
                    b'C' => Some((PickerKey::Right, 6)),
                    b'D' => Some((PickerKey::Left, 6)),
                    b'A' => Some((PickerKey::Up, 6)),
                    b'B' => Some((PickerKey::Down, 6)),
                    b'H' => Some((PickerKey::Home, 6)),
                    b'F' => Some((PickerKey::End, 6)),
                    _ => Some((PickerKey::Noop, 6)),
                },
                b'3' if buf.get(3) == Some(&b'~') => Some((PickerKey::DeleteForward, 4)),
                b'4' if buf.get(3) == Some(&b'~') => Some((PickerKey::End, 4)),
                b'5' if buf.get(3) == Some(&b'~') => Some((PickerKey::PageUp, 4)),
                b'6' if buf.get(3) == Some(&b'~') => Some((PickerKey::PageDown, 4)),
                _ => {
                    // Consume unknown CSI sequence (focus events, bracketed paste, mouse, CSI u)
                    // up to final byte (0x40..=0x7E) without cancelling the picker.
                    let end = buf
                        .iter()
                        .skip(2)
                        .position(|&b| (0x40..=0x7e).contains(&b))
                        .map_or(buf.len(), |p| p + 3);
                    Some((PickerKey::Noop, end))
                }
            }
        }
        b'O' => match buf.get(2).copied() {
            Some(b'A') => Some((PickerKey::Up, 3)),
            Some(b'B') => Some((PickerKey::Down, 3)),
            Some(b'C') => Some((PickerKey::Right, 3)),
            Some(b'D') => Some((PickerKey::Left, 3)),
            Some(b'H') => Some((PickerKey::Home, 3)),
            Some(b'F') => Some((PickerKey::End, 3)),
            _ => Some((PickerKey::Noop, buf.len().min(3))),
        },
        _ => Some((PickerKey::Noop, 2)),
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn parse_key_handles_ctrl_escape_and_utf8() {
        assert_eq!(parse_key(b"\x12"), Some((PickerKey::Down, 1)));
        assert_eq!(parse_key(b"\x13"), Some((PickerKey::CycleSort, 1)));
        assert_eq!(parse_key(b"\x04"), Some((PickerKey::ToggleScope, 1)));
        assert_eq!(parse_key(b"\x14"), Some((PickerKey::ToggleSource, 1)));
        assert_eq!(parse_key(b"\x18"), Some((PickerKey::DeleteEntry, 1)));
        assert_eq!(parse_key(b"\x1bd"), Some((PickerKey::DeleteEntry, 2)));
        assert_eq!(parse_key(b"\x1b[A"), Some((PickerKey::Up, 3)));
        assert_eq!(parse_key(b"\x1b[B"), Some((PickerKey::Down, 3)));
        assert_eq!(parse_key(b"\x1b"), Some((PickerKey::Cancel, 1)));
        assert_eq!(parse_key(b"\r"), Some((PickerKey::Enter, 1)));
        assert_eq!(parse_key("k".as_bytes()), Some((PickerKey::Char('k'), 1)));
        assert_eq!(parse_key(b"\t"), Some((PickerKey::TabNext, 1)));
        assert_eq!(parse_key(b"\x1b[Z"), Some((PickerKey::TabPrev, 3)));
    }

    #[test]
    fn parse_key_handles_delete_focus_bracketed_paste_and_editing_chords_safely() {
        // Physical Delete key must forward-delete query text, never nuke history.
        assert_eq!(parse_key(b"\x1b[3~"), Some((PickerKey::DeleteForward, 4)));
        // Focus-in / focus-out (Hyprland focus-follows-mouse, tmux) must never cancel.
        assert_eq!(parse_key(b"\x1b[I"), Some((PickerKey::Noop, 3)));
        assert_eq!(parse_key(b"\x1b[O"), Some((PickerKey::Noop, 3)));
        // Bracketed paste markers must not cancel the picker.
        assert_eq!(parse_key(b"\x1b[200~"), Some((PickerKey::Noop, 6)));
        assert_eq!(parse_key(b"\x1b[201~"), Some((PickerKey::Noop, 6)));
        // Unknown CSI / Alt chords / Ctrl keys must be ignored rather than cancelling.
        assert_eq!(parse_key(b"\x1b[1;5C"), Some((PickerKey::Right, 6)));
        assert_eq!(parse_key(b"\x1b[1;5D"), Some((PickerKey::Left, 6)));
        assert_eq!(parse_key(b"\x1b[999~"), Some((PickerKey::Noop, 6)));
        assert_eq!(parse_key(b"\x1b\x7f"), Some((PickerKey::DeleteWord, 2)));
        assert_eq!(parse_key(b"\x02"), Some((PickerKey::Left, 1)));
        assert_eq!(parse_key(b"\x06"), Some((PickerKey::Right, 1)));
        assert_eq!(parse_key(b"\x0c"), Some((PickerKey::Noop, 1)));
    }
}
