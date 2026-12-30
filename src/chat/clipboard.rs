//! The clipboard of Windows.

use std::{io::Error, time::Duration};

use anyhow::{Result, bail};
use windows_sys::Win32::{
    Foundation::GlobalFree,
    System::{
        DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
    },
};

const TEXT: u32 = 13;
/// Another program may hold it for a moment.
const TRIES: usize = 10;

/// As the programs of Windows write a text.
fn encode(text: &str) -> Vec<u16> {
    let text = text.replace("\r\n", "\n").replace('\0', "").replace('\n', "\r\n");
    text.encode_utf16().chain([0]).collect()
}

pub fn copy(text: &str) -> Result<()> {
    let text = encode(text);
    let mut tries = 0;
    // SAFETY: no window is named; what is opened is closed below.
    while unsafe { OpenClipboard(std::ptr::null_mut()) } == 0 {
        tries += 1;
        if tries == TRIES {
            bail!("the clipboard is not free: {}", Error::last_os_error());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // SAFETY: the memory has the size of the text, is written before it is given, and belongs to
    // Windows once it took it.
    let failed = unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, size_of_val(&*text));
        let place = if memory.is_null() { memory } else { GlobalLock(memory) };
        if place.is_null() {
            let error = Error::last_os_error();
            if !memory.is_null() {
                GlobalFree(memory);
            }
            Some(error)
        } else {
            std::ptr::copy_nonoverlapping(text.as_ptr(), place.cast(), text.len());
            GlobalUnlock(memory);
            if EmptyClipboard() == 0 || SetClipboardData(TEXT, memory).is_null() {
                let error = Error::last_os_error();
                GlobalFree(memory);
                Some(error)
            } else {
                None
            }
        }
    };
    // SAFETY: it was opened above.
    unsafe { CloseClipboard() };
    match failed {
        Some(error) => bail!("the clipboard refuses the text: {error}"),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "replaces what the user copied"]
    fn a_text_reaches_the_clipboard() {
        copy("Nunc: été\n日本").unwrap();
    }

    #[test]
    fn a_text_is_copied_as_windows_writes_it() {
        let text = String::from_utf16(&encode("é\nb\r\nc")).unwrap();
        assert_eq!(text, "é\r\nb\r\nc\0");
    }
}
