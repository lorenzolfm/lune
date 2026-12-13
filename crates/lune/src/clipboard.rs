use std::io::{ErrorKind, Write as _};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use luned::images::{self, Png, Refused};
use luned::log;
use luned::program::{self, Ran};

const READ: Duration = Duration::from_secs(10);
const WRITE: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(5);

const PRINTED_MAX: u64 = 2 * images::BYTES_MAX + 32;

struct Tool {
    program: &'static str,
    args: &'static [&'static str],
    says: Says,
}

#[derive(Clone, Copy)]
enum Says {
    Bytes,
    Printed,
}

const OSASCRIPT: Tool = Tool {
    program: "osascript",
    args: &["-e", "the clipboard as «class PNGf»"],
    says: Says::Printed,
};

const WL_PASTE: Tool = Tool {
    program: "wl-paste",
    args: &["--type", "image/png"],
    says: Says::Bytes,
};

const XCLIP: Tool = Tool {
    program: "xclip",
    args: &["-selection", "clipboard", "-t", "image/png", "-o"],
    says: Says::Bytes,
};

struct WriteTool<'a> {
    program: &'a str,
    args: &'a [&'a str],
}

const PBCOPY: WriteTool<'static> = WriteTool {
    program: "pbcopy",
    args: &[],
};

const WL_COPY: WriteTool<'static> = WriteTool {
    program: "wl-copy",
    args: &[],
};

const XCLIP_WRITE: WriteTool<'static> = WriteTool {
    program: "xclip",
    args: &["-selection", "clipboard"],
};

const XSEL: WriteTool<'static> = WriteTool {
    program: "xsel",
    args: &["--clipboard", "--input"],
};

enum Write {
    Absent,
    Failed,
    Copied,
}

enum Read {
    Absent,
    Nothing,
    Image(Png),
    Refused(String),
}

impl Tool {
    fn read(&self) -> Read {
        let Tool {
            program,
            args,
            says,
        } = self;
        let most = match says {
            Says::Bytes => images::BYTES_MAX,
            Says::Printed => PRINTED_MAX,
        };
        let mut command = Command::new(program);
        command.args(*args);
        let said = match program::run_up_to(&mut command, READ, most) {
            Ok(Ran::Ended { status, stdout, .. }) if status.success() => stdout,
            Ok(Ran::Ended { .. }) => return Read::Nothing,
            Ok(Ran::Stuck) => {
                log::say(&format!(
                    "clipboard: {program} did not answer in {}s",
                    READ.as_secs()
                ));
                return Read::Nothing;
            }
            Err(error) if error.kind() == ErrorKind::NotFound => return Read::Absent,
            Err(error) if error.kind() == ErrorKind::FileTooLarge => {
                let most = images::BYTES_MAX / (1024 * 1024);
                return Read::Refused(format!("the image on the clipboard is over {most} MiB"));
            }
            Err(error) => {
                log::say(&format!("clipboard: {program}: {error}"));
                return Read::Nothing;
            }
        };
        let bytes = match says {
            Says::Bytes => Some(said),
            Says::Printed => printed(&said),
        };
        match bytes.map(Png::new) {
            Some(Ok(png)) => Read::Image(png),
            Some(Err(Refused::TooLarge(why))) => Read::Refused(why),
            Some(Err(Refused::NotPng)) | None => Read::Nothing,
        }
    }
}

impl WriteTool<'_> {
    fn write(&self, text: &str, timeout: Duration) -> Write {
        let mut child = match Command::new(self.program)
            .args(self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) if error.kind() == ErrorKind::NotFound => return Write::Absent,
            Err(error) => {
                log::say(&format!("clipboard: {}: {error}", self.program));
                return Write::Failed;
            }
        };
        let Some(mut stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Write::Failed;
        };
        let bytes = text.as_bytes().to_vec();
        if let Err(error) = thread::Builder::new().spawn(move || {
            let _ = stdin.write_all(&bytes);
        }) {
            let _ = child.kill();
            let _ = child.wait();
            log::say(&format!("clipboard: {}: {error}", self.program));
            return Write::Failed;
        }
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Write::Copied,
                Ok(Some(status)) => {
                    log::say(&format!("clipboard: {} exited with {status}", self.program));
                    return Write::Failed;
                }
                Ok(None) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        let _ = child.kill();
                        let _ = child.wait();
                        log::say(&format!(
                            "clipboard: {} did not answer in {}s",
                            self.program,
                            timeout.as_secs()
                        ));
                        return Write::Failed;
                    }
                    thread::sleep(left.min(POLL));
                }
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    log::say(&format!("clipboard: {}: {error}", self.program));
                    return Write::Failed;
                }
            }
        }
    }
}

pub fn copy(text: &str) {
    let tools: &[WriteTool<'static>] = if cfg!(target_os = "macos") {
        &[PBCOPY]
    } else {
        &[WL_COPY, XCLIP_WRITE, XSEL]
    };
    copy_by(tools, text, WRITE);
}

fn copy_by(tools: &[WriteTool<'_>], text: &str, timeout: Duration) -> bool {
    let mut absent = Vec::new();
    for tool in tools {
        match tool.write(text, timeout) {
            Write::Absent => absent.push(tool.program),
            Write::Failed => {}
            Write::Copied => return true,
        }
    }
    if absent.len() == tools.len() && !absent.is_empty() {
        log::say(&format!(
            "clipboard: none of {} is on the PATH",
            absent.join(", ")
        ));
    }
    false
}

pub fn image() -> Result<Option<Png>, String> {
    if cfg!(target_os = "macos") {
        image_by(&[OSASCRIPT])
    } else {
        image_by(&[WL_PASTE, XCLIP])
    }
}

fn image_by(tools: &[Tool]) -> Result<Option<Png>, String> {
    let mut absent = Vec::new();
    for tool in tools {
        match tool.read() {
            Read::Absent => absent.push(tool.program),
            Read::Nothing => {}
            Read::Image(png) => return Ok(Some(png)),
            Read::Refused(why) => return Err(why),
        }
    }
    if absent.len() == tools.len() {
        log::say(&format!(
            "clipboard: none of {} is on the PATH",
            absent.join(", ")
        ));
    }
    Ok(None)
}

fn printed(said: &[u8]) -> Option<Vec<u8>> {
    const CLASS: &[u8] = b"PNGf";
    let class = said.windows(CLASS.len()).position(|word| word == CLASS)?;
    let digits = &said[class + CLASS.len()..];
    let end = digits
        .iter()
        .position(|digit| !digit.is_ascii_hexdigit())
        .unwrap_or(digits.len());
    let digits = &digits[..end];
    if digits.is_empty() || !digits.len().is_multiple_of(2) {
        return None;
    }
    let digit = |digit: u8| {
        char::from(digit)
            .to_digit(16)
            .and_then(|it| u8::try_from(it).ok())
    };
    let (pairs, _) = digits.as_chunks::<2>();
    pairs
        .iter()
        .map(|[high, low]| Some(digit(*high)? << 4 | digit(*low)?))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(script: &'static [&'static str], says: Says) -> Tool {
        Tool {
            program: "sh",
            args: script,
            says,
        }
    }

    fn image_of(tools: &[Tool]) -> Option<Vec<u8>> {
        let png = image_by(tools).unwrap()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let parts: Vec<_> = runtime.block_on(tokio_stream::StreamExt::collect(png.asked(None)));
        let part = |part: &luned::api::KeepImageRequest| match &part.part {
            Some(luned::api::keep_image_request::Part::Bytes(bytes)) => bytes.clone(),
            _ => Vec::new(),
        };
        Some(parts.iter().flat_map(part).collect())
    }

    #[test]
    fn data_as_applescript_prints_it_is_read_as_bytes() {
        let bytes = printed("«data PNGf89504E47»\n".as_bytes());
        assert_eq!(bytes, Some(vec![0x89, 0x50, 0x4e, 0x47]));
        assert_eq!(
            printed(b"\xc7data PNGf89504e47\xc8\n"),
            Some(vec![0x89, 0x50, 0x4e, 0x47])
        );
        assert_eq!(printed("«data TIFF89504E47»".as_bytes()), None);
        assert_eq!(printed("«data PNGf»".as_bytes()), None);
        assert_eq!(printed("«data PNGf895»".as_bytes()), None);
        assert_eq!(printed(b""), None);
    }

    #[test]
    fn the_first_tool_with_a_png_hands_it_over() {
        const FAILS: &[&str] = &["-c", "echo 'no image' >&2; exit 1"];
        const NOT_PNG: &[&str] = &["-c", "printf 'GIF89a'"];
        const GOOD: &[&str] = &["-c", r"printf '\211PNG\r\n\032\n!'"];
        const SECOND: &[&str] = &["-c", r"printf '\211PNG\r\n\032\n?'"];
        let absent = Tool {
            program: "lune-no-such-tool",
            args: &[],
            says: Says::Bytes,
        };
        let whole = |last: u8| {
            let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
            bytes.push(last);
            Some(bytes)
        };
        let (fails, not_png) = (tool(FAILS, Says::Bytes), tool(NOT_PNG, Says::Bytes));
        let (good, second) = (tool(GOOD, Says::Bytes), tool(SECOND, Says::Bytes));
        assert_eq!(
            image_of(&[absent, fails, not_png, good, second]),
            whole(b'!')
        );
        let absent = Tool {
            program: "lune-no-such-tool",
            args: &[],
            says: Says::Bytes,
        };
        let (fails, not_png) = (tool(FAILS, Says::Bytes), tool(NOT_PNG, Says::Bytes));
        assert_eq!(image_of(&[absent, fails, not_png]), None);
    }

    #[test]
    fn a_tool_loud_on_its_stderr_says_no_image_is_too_large() {
        const LOUD: &[&str] = &["-c", "head -c 16777217 /dev/zero >&2"];
        assert!(matches!(image_by(&[tool(LOUD, Says::Bytes)]), Ok(None)));
    }

    #[test]
    fn a_tool_that_prints_hands_over_the_bytes_printed() {
        const PRINTS: &[&str] = &["-c", "echo '«data PNGf89504E470D0A1A0A21»'"];
        let bytes = image_of(&[tool(PRINTS, Says::Printed)]);
        assert_eq!(bytes, Some(b"\x89PNG\r\n\x1a\n!".to_vec()));
    }

    #[test]
    fn an_image_too_large_is_no_image_to_send_and_says_so() {
        const LARGE: &[&str] = &["-c", "head -c 67108865 /dev/zero"];
        let refused = image_by(&[tool(LARGE, Says::Bytes)]).err();
        assert_eq!(
            refused.as_deref(),
            Some("the image on the clipboard is over 64 MiB")
        );
    }

    #[test]
    fn the_first_copy_tool_that_succeeds_receives_the_utf8_text() {
        let dir = tempfile::tempdir().unwrap();
        let first_path = dir.path().join("first.txt");
        let second_path = dir.path().join("second.txt");
        let first_arg = first_path.to_str().unwrap();
        let second_arg = second_path.to_str().unwrap();

        let absent = WriteTool {
            program: "lune-no-such-copy-tool",
            args: &[],
        };
        let fails = WriteTool {
            program: "sh",
            args: &["-c", "exit 1"],
        };
        let first_args = ["-c", r#"cat > "$1""#, "sh", first_arg];
        let second_args = ["-c", r#"cat > "$1""#, "sh", second_arg];
        let good = WriteTool {
            program: "sh",
            args: &first_args,
        };
        let second = WriteTool {
            program: "sh",
            args: &second_args,
        };

        let payload = "hello world\n日本語のテキスト — \"quoted\"\n";
        assert!(copy_by(&[absent, fails, good, second], payload, WRITE));
        assert_eq!(std::fs::read_to_string(&first_path).unwrap(), payload);
        assert!(
            !second_path.exists(),
            "copy stops after the first succeeding tool"
        );
    }

    #[test]
    fn copy_returns_false_when_all_tools_are_missing_or_fail() {
        let absent = WriteTool {
            program: "lune-no-such-copy-tool",
            args: &[],
        };
        assert!(!copy_by(&[absent], "text", WRITE));

        let fails_one = WriteTool {
            program: "sh",
            args: &["-c", "exit 1"],
        };
        let fails_two = WriteTool {
            program: "sh",
            args: &["-c", "exit 2"],
        };
        assert!(!copy_by(&[fails_one, fails_two], "text", WRITE));
    }

    #[test]
    fn copy_does_not_hang_when_a_tool_forks_a_background_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let out_path = dir.path().join("daemon.txt");
        let out_arg = out_path.to_str().unwrap();
        let daemon_args = ["-c", r#"cat > "$1"; (sleep 30) & exit 0"#, "sh", out_arg];
        let daemon = WriteTool {
            program: "sh",
            args: &daemon_args,
        };

        let started = Instant::now();
        assert!(copy_by(&[daemon], "forked clipboard text", WRITE));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "detached stdout/stderr lets a forking clipboard daemon return immediately"
        );
        assert_eq!(
            std::fs::read_to_string(&out_path).unwrap(),
            "forked clipboard text"
        );
    }

    #[test]
    fn copy_kills_a_stuck_tool_after_timeout() {
        let stuck = WriteTool {
            program: "sh",
            args: &["-c", "sleep 10"],
        };
        let started = Instant::now();
        assert!(!copy_by(
            &[stuck],
            "timeout text",
            Duration::from_millis(100)
        ));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "stuck clipboard tool is killed promptly at timeout"
        );
    }
}
