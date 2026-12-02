//! Reads the command line of a process from what the kernel's `KERN_PROCARGS2` gives. Pure.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;

/// The arguments in a `KERN_PROCARGS2` buffer: the argument count as a native `int`, the path the program was
/// started from, NUL bytes that pad it, then the arguments, each ending in a NUL, then the environment. None when
/// the buffer is shorter than it says.
pub(crate) fn arguments(buf: &[u8]) -> Option<Vec<OsString>> {
    let (count, rest) = buf.split_first_chunk::<4>()?;
    let count = usize::try_from(i32::from_ne_bytes(*count)).ok()?;
    let path_end = rest.iter().position(|byte| *byte == 0)?;
    let start = path_end + rest[path_end..].iter().position(|byte| *byte != 0)?;
    let mut args = Vec::with_capacity(count.min(64));
    let mut left = &rest[start..];
    for _ in 0..count {
        let end = left.iter().position(|byte| *byte == 0)?;
        args.push(OsString::from_vec(left[..end].to_vec()));
        left = &left[end + 1..];
    }
    Some(args)
}

#[cfg(test)]
mod tests {
    use super::arguments;

    fn buffer(count: i32, rest: &[u8]) -> Vec<u8> {
        let mut buf = count.to_ne_bytes().to_vec();
        buf.extend_from_slice(rest);
        buf
    }

    #[test]
    fn the_arguments_follow_the_padded_program_path() {
        let buf = buffer(3, b"/opt/homebrew/bin/ffmpeg\0\0\0\0ffmpeg\0-i\0/data/rec-42-0/seg-000.mkv\0PATH=/usr/bin\0");
        let args = arguments(&buf).unwrap_or_default();
        assert_eq!(args, ["ffmpeg", "-i", "/data/rec-42-0/seg-000.mkv"]);
    }

    #[test]
    fn a_buffer_shorter_than_its_count_gives_nothing() {
        assert_eq!(arguments(&buffer(3, b"/bin/ffmpeg\0\0ffmpeg\0-i\0")), None);
        assert_eq!(arguments(&[1, 0]), None);
        assert_eq!(arguments(&buffer(-1, b"/bin/x\0\0x\0")), None);
    }
}
